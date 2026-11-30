use std::{
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal as _, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tracing_appender::non_blocking::{ErrorCounter, NonBlocking, NonBlockingBuilder, WorkerGuard};
use tracing_subscriber::{
    EnvFilter,
    fmt::{
        FmtContext, FormatEvent, FormatFields, FormattedFields, format::Writer, writer::MakeWriter,
    },
    prelude::*,
    registry::LookupSpan,
};

const DEFAULT_FILTER: &str = "kitling=info,engine=info,runtime=info,storage=info,harnesses=info";
const FILE_BYTES: u64 = 8 * 1024 * 1024;
/// The current file and its rotated copies (`kitling.log`, `.1` to `.3`).
pub(crate) const FILE_COUNT: usize = 4;
const RECORD_BYTES: usize = 64 * 1024;
/// Records one callsite writes with the same fields within [`REPEAT_WINDOW`] before the rest
/// are counted instead of written.
const REPEAT_LIMIT: usize = 10;
const REPEAT_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
/// Distinct repeating records tracked at once; past it, windows that ended are forgotten.
const REPEAT_KEYS: usize = 1024;

/// Keep routine terminal output short; the file layer retains the current span.
struct ConsoleFormat;

impl<S, N> FormatEvent<S, N> for ConsoleFormat
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        let metadata = event.metadata();
        write!(writer, "{} ", chrono::Utc::now().format("%H:%M:%S%.3f"))?;
        let colour = match *metadata.level() {
            tracing::Level::ERROR => "31",
            tracing::Level::WARN => "33",
            tracing::Level::INFO => "32",
            tracing::Level::DEBUG | tracing::Level::TRACE => "36",
        };
        if writer.has_ansi_escapes() {
            write!(writer, "\x1b[{colour}m{:5}\x1b[0m ", metadata.level())?;
        } else {
            write!(writer, "{:5} ", metadata.level())?;
        }
        write!(
            writer,
            "{}: ",
            metadata
                .target()
                .strip_prefix("kitling::")
                .unwrap_or_else(|| metadata.target())
        )?;
        ctx.field_format().format_fields(writer.by_ref(), event)?;
        writeln!(writer)?;
        // Show the affected target once, not every ancestor's scheduling history.
        if let Some(span) = ctx.event_scope().and_then(|mut scope| {
            scope.find(|span| span.metadata().name() == "harness.reconcile_target")
        }) && let Some(fields) = span.extensions().get::<FormattedFields<N>>()
        {
            writeln!(writer, "    {fields}")?;
        }
        Ok(())
    }
}

pub(crate) struct LoggingGuard {
    worker: Option<WorkerGuard>,
    dropped: Option<ErrorCounter>,
}

impl Drop for LoggingGuard {
    fn drop(&mut self) {
        tracing::info!("logging shutdown requested");
        if let Some(counter) = &self.dropped {
            let dropped = counter.dropped_lines();
            if dropped > 0 {
                eprintln!(
                    "Kitling diagnostic capture dropped {dropped} records because its queue was full"
                );
            }
        }
        drop(self.worker.take());
    }
}

/// Where the log files are: `KITLING_LOG_DIR`, else `~/Library/Logs/Kitling`.
pub(crate) fn log_directory() -> Option<PathBuf> {
    std::env::var_os("KITLING_LOG_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Logs/Kitling"))
        })
}

/// Starts capture; the first record names `session_id`, which the session marker
/// (`session_marker`) also holds, so a session that didn't quit cleanly can find its lines.
pub(crate) fn initialize(session_id: &str) -> LoggingGuard {
    let (filter, from_env) = match EnvFilter::try_from_default_env() {
        Ok(filter) => (filter, true),
        Err(error) => {
            if std::env::var_os("RUST_LOG").is_some() {
                eprintln!("Invalid RUST_LOG; using Kitling defaults: {error}");
            }
            (EnvFilter::new(DEFAULT_FILTER), false)
        }
    };
    let span_list = full_span_context(from_env, filter.max_level_hint());
    let directory = log_directory();
    let sink = directory.as_deref().map_or_else(
        || {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no log directory is available",
            ))
        },
        |directory| RotatingLog::open(directory, FILE_BYTES),
    );
    let mut guard = LoggingGuard {
        worker: None,
        dropped: None,
    };
    let writer = match sink {
        Ok(sink) => {
            let (writer, worker) = NonBlockingBuilder::default()
                .buffered_lines_limit(512)
                .thread_name("kitling-logs")
                .finish(sink);
            guard.dropped = Some(writer.error_counter());
            guard.worker = Some(worker);
            Some(CaptureWriter {
                dropped: writer.error_counter(),
                writer,
                reported: Arc::new(AtomicUsize::new(0)),
            })
        }
        Err(error) => {
            eprintln!("Kitling file logging unavailable; using stderr: {error}");
            None
        }
    };
    let use_colour = io::stderr().is_terminal()
        && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
    let console = tracing_subscriber::fmt::layer()
        .with_ansi(use_colour)
        .event_format(ConsoleFormat)
        .with_writer(io::stderr);
    let file = writer.map(|writer| {
        tracing_subscriber::fmt::layer()
            .json()
            .with_current_span(true)
            .with_span_list(span_list)
            .with_target(true)
            .with_ansi(false)
            .with_thread_ids(true)
            .with_writer(writer.clone())
            .with_filter(RepeatLimit::new(writer))
    });
    let result = tracing_subscriber::registry()
        .with(filter)
        .with(console)
        .with(file)
        .try_init();
    if let Err(error) = result {
        eprintln!("Failed to initialize Kitling tracing: {error}");
        drop(guard.worker.take());
        guard.dropped = None;
        return guard;
    }
    let previous_panic_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let thread = std::thread::current();
        tracing::error!(
            location = ?panic.location(),
            thread_name = thread.name().unwrap_or("unnamed"),
            backtrace = %std::backtrace::Backtrace::force_capture(),
            "Rust panic observed"
        );
        previous_panic_hook(panic);
    }));
    // `desktop_app::help::SESSION_START_MESSAGE` finds a session's lines by this message.
    tracing::info!(
        session_id,
        process_id = std::process::id(),
        version = env!("CARGO_PKG_VERSION"),
        debug_build = cfg!(debug_assertions),
        file_capture = guard.worker.is_some(),
        log_directory = ?directory,
        "Kitling logging initialized"
    );
    guard
}

/// Whether file records carry every enclosing span, not just the current one: only when someone
/// asked for more detail (`RUST_LOG`, or a filter at debug or finer). Routine records otherwise
/// repeat each ancestor's scheduling fields on every line.
fn full_span_context(
    from_env: bool,
    max_level: Option<tracing_subscriber::filter::LevelFilter>,
) -> bool {
    from_env
        || max_level.is_none_or(|level| level >= tracing_subscriber::filter::LevelFilter::DEBUG)
}

/// The file layer's repeat limiter: each callsite writes a record with the same fields at most
/// [`REPEAT_LIMIT`] times per [`REPEAT_WINDOW`]; the rest are counted, and the next record from
/// that callsite after the window ends is preceded by one "suppressed N similar records" line.
struct RepeatLimit<W> {
    writer: W,
    clock: Box<dyn Fn() -> std::time::Instant + Send + Sync>,
    windows: std::sync::Mutex<
        std::collections::HashMap<(tracing::callsite::Identifier, u64), RepeatWindow>,
    >,
}

struct RepeatWindow {
    started: std::time::Instant,
    written: usize,
    suppressed: usize,
}

impl<W> RepeatLimit<W> {
    fn new(writer: W) -> Self {
        Self::with_clock(writer, std::time::Instant::now)
    }

    fn with_clock(
        writer: W,
        clock: impl Fn() -> std::time::Instant + Send + Sync + 'static,
    ) -> Self {
        Self {
            writer,
            clock: Box::new(clock),
            windows: std::sync::Mutex::default(),
        }
    }

    /// Whether this record is written, and how many like it the window that just ended held
    /// back.
    fn admit(
        &self,
        key: (tracing::callsite::Identifier, u64),
        now: std::time::Instant,
    ) -> (bool, Option<usize>) {
        let mut windows = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if windows.len() >= REPEAT_KEYS && !windows.contains_key(&key) {
            windows
                .retain(|_, window| now.saturating_duration_since(window.started) < REPEAT_WINDOW);
            if windows.len() >= REPEAT_KEYS {
                windows.clear();
            }
        }
        let window = windows.entry(key).or_insert(RepeatWindow {
            started: now,
            written: 0,
            suppressed: 0,
        });
        let mut ended = None;
        if now.saturating_duration_since(window.started) >= REPEAT_WINDOW {
            ended = (window.suppressed > 0).then_some(window.suppressed);
            *window = RepeatWindow {
                started: now,
                written: 0,
                suppressed: 0,
            };
        }
        let admitted = if window.written < REPEAT_LIMIT {
            window.written += 1;
            true
        } else {
            window.suppressed += 1;
            false
        };
        drop(windows);
        (admitted, ended)
    }
}

impl<S, W> tracing_subscriber::layer::Filter<S> for RepeatLimit<W>
where
    W: for<'a> MakeWriter<'a> + 'static,
{
    fn enabled(
        &self,
        _metadata: &tracing::Metadata<'_>,
        _context: &tracing_subscriber::layer::Context<'_, S>,
    ) -> bool {
        true
    }

    fn event_enabled(
        &self,
        event: &tracing::Event<'_>,
        _context: &tracing_subscriber::layer::Context<'_, S>,
    ) -> bool {
        struct FieldHash(std::collections::hash_map::DefaultHasher);
        impl tracing::field::Visit for FieldHash {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                use std::hash::Hash as _;
                field.name().hash(&mut self.0);
                format!("{value:?}").hash(&mut self.0);
            }
        }
        let metadata = event.metadata();
        let mut fields = FieldHash(std::collections::hash_map::DefaultHasher::new());
        event.record(&mut fields);
        let (admitted, suppressed) = self.admit(
            (metadata.callsite(), std::hash::Hasher::finish(&fields.0)),
            (self.clock)(),
        );
        if let Some(suppressed) = suppressed {
            let summary = serde_json::json!({
                "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
                "level": metadata.level().as_str(),
                "fields": {
                    "message": format!("suppressed {suppressed} similar records"),
                    "suppressed": suppressed,
                    "callsite": format!(
                        "{}:{}",
                        metadata.file().unwrap_or("unknown"),
                        metadata.line().unwrap_or(0)
                    ),
                },
                "target": metadata.target(),
            });
            // Best effort, as every record is: the writer reports its own failures.
            let _ = writeln!(self.writer.make_writer_for(metadata), "{summary}");
        }
        admitted
    }
}

struct RotatingLog {
    directory: PathBuf,
    file: File,
    bytes: u64,
    limit: u64,
    lock: File,
    failed: bool,
}

impl Drop for RotatingLog {
    fn drop(&mut self) {
        // A concurrently forked child may retain the descriptor until exec; close alone can
        // therefore prolong the lock beyond this writer's lifetime.
        if let Err(error) = self.lock.unlock() {
            eprintln!("Kitling diagnostic capture lock release failed: {error}");
        }
    }
}

#[derive(Clone)]
struct CaptureWriter {
    writer: NonBlocking,
    dropped: ErrorCounter,
    reported: Arc<AtomicUsize>,
}

impl<'a> MakeWriter<'a> for CaptureWriter {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl Write for CaptureWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.writer.write_all(&bounded_record(buffer))?;
        let dropped = self.dropped.dropped_lines();
        let reported = self.reported.load(Ordering::Relaxed);
        if dropped > 0
            && dropped >= reported.saturating_mul(2).max(1)
            && self
                .reported
                .compare_exchange(reported, dropped, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            eprintln!("Kitling diagnostic queue saturated: {dropped} records dropped");
        }
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

fn bounded_record(buffer: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if buffer.len() <= RECORD_BYTES {
        return buffer.into();
    }
    // Leave room for JSON escaping (up to six bytes per input byte) and metadata.
    // A replacement record keeps even oversized panic/backtrace output valid JSONL.
    let limit = RECORD_BYTES / 8;
    let end = std::str::from_utf8(buffer).map_or(limit, |text| text.floor_char_boundary(limit));
    let mut record = serde_json::json!({
        "level": "WARN",
        "target": "kitling::logging",
        "fields": {
            "message": "diagnostic record truncated",
            "truncated": true,
            "original_bytes": buffer.len(),
            "preview": String::from_utf8_lossy(&buffer[..end]),
        },
    })
    .to_string();
    record.push('\n');
    record.into_bytes().into()
}

impl RotatingLog {
    fn open(directory: &Path, limit: u64) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        let lock = open_file(&directory.join("capture.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let file = open_file(&directory.join("kitling.log"))?;
        let bytes = file.metadata()?.len();
        Ok(Self {
            directory: directory.to_owned(),
            file,
            bytes,
            limit,
            lock,
            failed: false,
        })
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.file.flush()?;
        for index in (1..FILE_COUNT).rev() {
            let source = self.path(index - 1);
            let destination = self.path(index);
            match fs::symlink_metadata(&source) {
                Ok(metadata) if metadata.is_file() => {
                    fs::rename(source, destination)?;
                }
                Ok(_) => {
                    return Err(io::Error::other(
                        "diagnostic rotation source is not a regular file",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        self.file = open_file(&self.path(0))?;
        self.bytes = 0;
        Ok(())
    }

    fn path(&self, index: usize) -> PathBuf {
        self.directory.join(log_file_name(index))
    }

    /// Appends one record. `CaptureWriter`, the only production writer, already bounded it.
    fn write_record(&mut self, record: &[u8]) -> io::Result<()> {
        let length = record.len() as u64;
        if self.bytes > 0 && self.bytes.saturating_add(length) > self.limit {
            self.rotate()?;
        }
        self.file.write_all(record)?;
        self.bytes = self.bytes.saturating_add(length);
        Ok(())
    }
}

/// The name of log file `index`: `kitling.log`, then its rotated copies `kitling.log.1` (the
/// newest) to `kitling.log.3`.
pub(crate) fn log_file_name(index: usize) -> String {
    if index == 0 {
        "kitling.log".to_owned()
    } else {
        format!("kitling.log.{index}")
    }
}

impl Write for RotatingLog {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        match self.write_record(buffer) {
            Ok(()) => {
                if self.failed {
                    eprintln!("Kitling file logging recovered");
                }
                self.failed = false;
                Ok(buffer.len())
            }
            Err(error) => {
                if !self.failed {
                    eprintln!("Kitling file logging failed: {error}");
                }
                self.failed = true;
                Err(error)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let result = self.file.flush();
        if let Err(error) = &result {
            if !self.failed {
                eprintln!("Kitling file logging flush failed: {error}");
            }
            self.failed = true;
        }
        result
    }
}

fn open_file(path: &Path) -> io::Result<File> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(io::Error::other(
                "diagnostic destination is not a regular file",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
#[path = "logging_tests.rs"]
mod tests;
