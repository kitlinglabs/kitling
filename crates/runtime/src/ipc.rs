//! The per-user Unix domain socket that carries `kitling.cli/1` sessions to a running host.
//!
//! The socket lives at `<support directory>/run/kitling.sock` (on macOS
//! `~/Library/Application Support/Kitling/run/kitling.sock`); when that path is too long for a
//! Unix socket (104 bytes or more) it is `$TMPDIR/kitling-<short hash of the support
//! directory>.sock` instead. A missing socket directory is
//! created owner-only (0700); an existing one (such as a `KITLING_SOCKET` parent) must already be
//! private to this user and is never re-permissioned. The socket itself is 0600, so only the user
//! who started the host can connect: the directory permission is the same-user guarantee. Peer
//! credentials are not checked separately because the standard library does not expose them on
//! stable Rust and this crate forbids `unsafe`.
//!
//! A session is one connection: the client sends a [`Hello`], the server answers with a
//! [`Welcome`] (or a failure and closes), then each request line gets one response line. Each
//! connection runs on its own thread; the server admits at most
//! [`ServerConfig::max_connections`] at once and answers the rest with `busy` without waiting on
//! them. A session idle for [`ServerConfig::idle_timeout`] is closed, and a response that cannot
//! be written within [`SESSION_WRITE_TIMEOUT`] ends its session.

use crate::preferences::support_directory;
use engine::operation::Actor;
use protocol::{
    framing::{
        DEFAULT_MAX_FRAME_BYTES, FrameError, Hello, Welcome, accept_hello, read_frame, write_frame,
    },
    request::RequestEnvelope,
    response::{ErrorBody, ErrorCode, Response, to_data},
};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    io::{self, BufReader},
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// File name of the socket inside the run directory.
const SOCKET_FILE_NAME: &str = "kitling.sock";

/// Connections one server serves at once.
pub const DEFAULT_MAX_CONNECTIONS: usize = 16;

/// How long a client waits for the handshake before treating the host as unavailable.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a session may sit between requests before the server closes it.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_mins(1);

/// How long the server waits for a client to take a response before ending its session.
pub const SESSION_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// The longest pause between retries after the listener fails to accept (for example `EMFILE`).
const MAX_ACCEPT_BACKOFF: Duration = Duration::from_secs(1);

/// Environment variable that overrides the socket path for the app and the CLI alike.
pub const SOCKET_ENV: &str = "KITLING_SOCKET";

/// The longest socket path the platform accepts: `sun_path` holds 104 bytes on macOS, including
/// its terminating NUL.
const MAX_SOCKET_PATH_BYTES: usize = 104;

/// The socket path for this user, which the app and the CLI both resolve here, so they agree.
///
/// It is [`SOCKET_ENV`] when set, else `<support>/run/kitling.sock` (or a short private fallback
/// when that is too long, see [`socket_path_for`]), or `None` when no support directory exists.
#[must_use]
pub fn default_socket_path() -> Option<PathBuf> {
    std::env::var_os(SOCKET_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            support_directory().map(|directory| socket_path_for(&directory, &std::env::temp_dir()))
        })
}

/// `<support>/run/kitling.sock`, unless that path is too long for a Unix socket: then
/// `<temp>/kitling-<hash>.sock`, where `<hash>` is a short stable hash of `support` (so each
/// support directory keeps its own socket). On macOS `$TMPDIR` is a per-user 0700 directory, so
/// the fallback stays private to this user.
fn socket_path_for(support: &Path, temp: &Path) -> PathBuf {
    let preferred = support.join("run").join(SOCKET_FILE_NAME);
    if preferred.as_os_str().len() < MAX_SOCKET_PATH_BYTES {
        return preferred;
    }
    // FNV-1a: stable across builds, unlike `DefaultHasher`, so the app and the CLI agree.
    let hash = support
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    temp.join(format!("kitling-{:08x}.sock", hash >> 32))
}

/// Serves requests arriving on the socket.
pub trait Handler: Send + Sync + 'static {
    /// Decides whether a session for `library` (the host's current Library when `None`) may
    /// open.
    ///
    /// # Errors
    ///
    /// Returns the failure the client receives instead of a welcome, typically
    /// `app_unavailable` when this host does not serve that Library.
    fn accept(&self, library: Option<&Path>) -> Result<(), ErrorBody>;

    /// Handles one request of an accepted session; `library` is the session's, resolved
    /// (`std::fs::canonicalize`) once when the session opened.
    fn handle(
        &self,
        library: Option<&Path>,
        envelope: RequestEnvelope,
        session: &Actor,
    ) -> Response;

    /// Asks requests still being handled when shutdown's drain ends to give up promptly, so their
    /// session threads can be joined. The default does nothing.
    fn interrupt(&self) {}
}

/// Where and how a server listens.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub socket_path: PathBuf,
    pub max_connections: usize,
    /// How long an accepted session may wait between requests before it is closed.
    pub idle_timeout: Duration,
}

impl ServerConfig {
    /// A configuration for `socket_path` with the default connection bound and idle timeout.
    #[must_use]
    pub const fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
        }
    }
}

/// Connections the server is serving, so shutdown can stop idle ones and wait for the rest.
#[derive(Default)]
struct Connections {
    streams: Mutex<HashMap<u64, UnixStream>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    next: AtomicU64,
}

impl Connections {
    fn active(&self) -> usize {
        self.streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// A running socket server. Dropping it without [`IpcServer::shutdown`] also stops it.
pub struct IpcServer {
    socket_path: PathBuf,
    stopping: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    connections: Arc<Connections>,
    handler: Arc<dyn Handler>,
}

impl IpcServer {
    /// Binds the socket and starts accepting sessions for `handler`.
    ///
    /// # Errors
    ///
    /// Returns `AddrInUse` when another live server already listens on the path, and any error
    /// creating the run directory or binding the socket.
    pub fn start(config: ServerConfig, handler: Arc<dyn Handler>) -> io::Result<Self> {
        let listener = bind(&config.socket_path)?;
        let stopping = Arc::new(AtomicBool::new(false));
        let connections = Arc::new(Connections::default());
        let accept_thread = {
            let stopping = Arc::clone(&stopping);
            let connections = Arc::clone(&connections);
            let handler = Arc::clone(&handler);
            let limits = SessionLimits {
                max_connections: config.max_connections.max(1),
                idle_timeout: config.idle_timeout,
            };
            thread::Builder::new()
                .name("kitling-ipc-accept".to_owned())
                .spawn(move || accept_loop(&listener, &stopping, &connections, &handler, limits))?
        };
        Ok(Self {
            socket_path: config.socket_path,
            stopping,
            accept_thread: Some(accept_thread),
            connections,
            handler,
        })
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Stops accepting, removes the socket, lets in-flight requests finish, and closes idle
    /// sessions. After most of `drain`, sessions still handling a request are signalled: their
    /// streams are closed and the handler is interrupted. Session threads are joined within
    /// `drain`; one whose handler ignores the interrupt is left to exit on its own.
    pub fn shutdown(mut self, drain: Duration) {
        self.stop(drain);
    }

    fn stop(&mut self, drain: Duration) {
        if self.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        let started = Instant::now();
        // Wake the blocking accept so it observes the stop flag.
        let _ = UnixStream::connect(&self.socket_path);
        if let Some(accept) = self.accept_thread.take() {
            let _ = accept.join();
        }
        let _ = fs::remove_file(&self.socket_path);
        // Closing the read half ends idle sessions at their next read; a request already being
        // handled still writes its response.
        self.close_streams(std::net::Shutdown::Read);
        let join_deadline = started + drain;
        let drain_deadline = started + drain.mul_f32(0.8);
        while self.connections.active() > 0 && Instant::now() < drain_deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if self.connections.active() > 0 {
            // In-flight requests outlived the drain: close their streams so clients see the
            // session end, and ask the handler to abandon the work so the threads can exit.
            // Write half only: the read half is already shut, and on macOS `Shutdown::Both` on
            // such a socket fails with ENOTCONN without closing the write half, so the client
            // would never see EOF. Shutting the write half alone delivers EOF, and together with
            // the earlier read shutdown leaves the stream fully closed.
            self.close_streams(std::net::Shutdown::Write);
            self.handler.interrupt();
        }
        let threads = std::mem::take(
            &mut *self
                .connections
                .threads
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        while threads.iter().any(|thread| !thread.is_finished()) && Instant::now() < join_deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let (finished, running): (Vec<_>, Vec<_>) =
            threads.into_iter().partition(JoinHandle::is_finished);
        for thread in finished {
            let _ = thread.join();
        }
        if !running.is_empty() {
            tracing::warn!(
                sessions = running.len(),
                "kitling socket sessions did not finish within the shutdown budget"
            );
        }
    }

    fn close_streams(&self, how: std::net::Shutdown) {
        for stream in self
            .connections
            .streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
        {
            let _ = stream.shutdown(how);
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.stop(Duration::from_secs(1));
    }
}

/// Readies the socket directory, clears a stale socket, and binds a 0600 socket.
///
/// The directory must be private ([`crate::private_fs::private_directory`]).
fn bind(path: &Path) -> io::Result<UnixListener> {
    use std::os::unix::fs::MetadataExt as _;
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket path has no parent"))?;
    let metadata = crate::private_fs::private_directory(directory, "the Kitling socket")?;
    match fs::symlink_metadata(path) {
        Ok(existing) if existing.file_type().is_socket() => {
            if UnixStream::connect(path).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("another Kitling host is listening on {}", path.display()),
                ));
            }
            fs::remove_file(path)?;
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists and is not a socket", path.display()),
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    // The new socket is owned by this process's user; the directory must be too.
    if fs::symlink_metadata(path)?.uid() != metadata.uid() {
        drop(listener);
        let _ = fs::remove_file(path);
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is owned by another user", directory.display()),
        ));
    }
    Ok(listener)
}

/// Per-session bounds the accept loop applies.
#[derive(Clone, Copy)]
struct SessionLimits {
    max_connections: usize,
    idle_timeout: Duration,
}

fn accept_loop(
    listener: &UnixListener,
    stopping: &AtomicBool,
    connections: &Arc<Connections>,
    handler: &Arc<dyn Handler>,
    limits: SessionLimits,
) {
    let mut backoff = Duration::ZERO;
    for stream in listener.incoming() {
        if stopping.load(Ordering::SeqCst) {
            return;
        }
        let stream = match stream {
            Ok(stream) => {
                backoff = Duration::ZERO;
                stream
            }
            Err(error) => {
                // A persistent failure such as running out of descriptors must not spin.
                backoff = (backoff * 2).clamp(Duration::from_millis(10), MAX_ACCEPT_BACKOFF);
                tracing::debug!(%error, ?backoff, "kitling socket accept failed");
                thread::sleep(backoff);
                continue;
            }
        };
        if connections.active() >= limits.max_connections {
            refuse_busy(stream);
            continue;
        }
        let id = connections.next.fetch_add(1, Ordering::Relaxed);
        let Ok(registered) = stream.try_clone() else {
            continue;
        };
        connections
            .streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, registered);
        let connections_for_thread = Arc::clone(connections);
        let handler = Arc::clone(handler);
        let spawned = thread::Builder::new()
            .name("kitling-ipc-session".to_owned())
            .spawn(move || {
                if let Err(error) = serve(stream, handler.as_ref(), limits.idle_timeout) {
                    tracing::debug!(%error, "kitling socket session ended with an error");
                }
                connections_for_thread
                    .streams
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
            });
        let mut threads = connections
            .threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        threads.retain(|thread| !thread.is_finished());
        match spawned {
            Ok(thread) => threads.push(thread),
            Err(error) => {
                tracing::warn!(%error, "could not start a kitling socket session");
                connections
                    .streams
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
            }
        }
    }
}

/// Answers `busy` without waiting: the small frame fits the socket buffer, and a client that
/// cannot take it immediately simply sees the connection close.
fn refuse_busy(mut stream: UnixStream) {
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let _ = write_frame(
        &mut stream,
        &Response::failure(
            ErrorBody::new(
                ErrorCode::Busy,
                "the Kitling host is serving too many sessions",
            ),
            None,
        ),
        DEFAULT_MAX_FRAME_BYTES,
    );
}

/// Serves one session: handshake, then one response per request line until end of stream or
/// until the client stays idle for `idle_timeout`.
fn serve(
    stream: UnixStream,
    handler: &dyn Handler,
    idle_timeout: Duration,
) -> Result<(), FrameError> {
    let mut writer = stream.try_clone().map_err(FrameError::Io)?;
    writer
        .set_write_timeout(Some(SESSION_WRITE_TIMEOUT))
        .map_err(FrameError::Io)?;
    stream
        .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
        .map_err(FrameError::Io)?;
    let mut reader = BufReader::new(stream);
    let Some(hello) = read_frame::<_, Hello>(&mut reader, DEFAULT_MAX_FRAME_BYTES)? else {
        return Ok(());
    };
    // Resolved once per session (a filesystem call), not on every request.
    let library = hello
        .library
        .as_deref()
        .map(|library| std::fs::canonicalize(library).unwrap_or_else(|_| PathBuf::from(library)));
    let accepted = accept_hello(&hello).and_then(|(welcome, actor)| {
        handler.accept(library.as_deref())?;
        Ok((welcome, actor))
    });
    let (welcome, session) = match accepted {
        Ok(accepted) => accepted,
        Err(error) => {
            return write_frame(
                &mut writer,
                &Response::failure(error, None),
                DEFAULT_MAX_FRAME_BYTES,
            );
        }
    };
    let welcome = to_data(&welcome).map_or_else(
        |error| Response::failure(error, None),
        |data| Response::success(data, None),
    );
    write_frame(&mut writer, &welcome, DEFAULT_MAX_FRAME_BYTES)?;
    reader
        .get_ref()
        .set_read_timeout(Some(idle_timeout.max(Duration::from_millis(1))))
        .map_err(FrameError::Io)?;
    loop {
        let frame = match read_frame::<_, Value>(&mut reader, DEFAULT_MAX_FRAME_BYTES) {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(()),
            Err(FrameError::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                tracing::debug!("closing an idle kitling socket session");
                return Ok(());
            }
            Err(error @ (FrameError::Json(_) | FrameError::TooLarge { .. })) => {
                let response =
                    Response::failure(ErrorBody::new(ErrorCode::Usage, error.to_string()), None);
                write_frame(&mut writer, &response, DEFAULT_MAX_FRAME_BYTES)?;
                if matches!(error, FrameError::TooLarge { .. }) {
                    return Ok(());
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        let response = match RequestEnvelope::from_frame(frame) {
            Ok(envelope) => handler.handle(library.as_deref(), envelope, &session),
            Err(error) => Response::failure(error, None),
        };
        match write_frame(&mut writer, &response, DEFAULT_MAX_FRAME_BYTES) {
            Err(FrameError::TooLarge { max_bytes }) => write_frame(
                &mut writer,
                &Response::failure(
                    ErrorBody::new(
                        ErrorCode::Internal,
                        format!("the response exceeds the {max_bytes}-byte frame limit"),
                    ),
                    None,
                ),
                DEFAULT_MAX_FRAME_BYTES,
            )?,
            result => result?,
        }
    }
}

/// Why a client session could not be used.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// No host is listening, or it did not complete the handshake in time.
    #[error("the Kitling app is not reachable: {0}")]
    Unavailable(#[source] io::Error),
    /// The host refused the session.
    #[error("the Kitling app refused the session: {}", .0.message)]
    Refused(ErrorBody),
    /// The session broke mid-request.
    #[error("the Kitling app session failed: {0}")]
    Frame(#[from] FrameError),
}

/// One client session with a running host.
pub struct IpcClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    welcome: Welcome,
}

impl IpcClient {
    /// Connects to `socket_path` and completes the handshake within [`HANDSHAKE_TIMEOUT`].
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Unavailable`] when nothing is listening or the handshake times out,
    /// and [`ClientError::Refused`] when the host rejects the session.
    pub fn connect(socket_path: &Path, hello: &Hello) -> Result<Self, ClientError> {
        let stream = UnixStream::connect(socket_path).map_err(ClientError::Unavailable)?;
        stream
            .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
            .map_err(ClientError::Unavailable)?;
        stream
            .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
            .map_err(ClientError::Unavailable)?;
        let mut writer = stream.try_clone().map_err(ClientError::Unavailable)?;
        let mut reader = BufReader::new(stream);
        write_frame(&mut writer, hello, DEFAULT_MAX_FRAME_BYTES).map_err(unavailable)?;
        let response = read_frame::<_, Response>(&mut reader, DEFAULT_MAX_FRAME_BYTES)
            .map_err(unavailable)?
            .ok_or_else(|| {
                ClientError::Unavailable(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the host closed the session during the handshake",
                ))
            })?;
        if let Some(error) = response.error {
            return Err(ClientError::Refused(error));
        }
        let welcome = response
            .data
            .map(serde_json::from_value::<Welcome>)
            .transpose()
            .map_err(FrameError::Json)?
            .ok_or_else(|| {
                ClientError::Refused(ErrorBody::new(
                    ErrorCode::Internal,
                    "the host sent no welcome",
                ))
            })?;
        reader
            .get_ref()
            .set_read_timeout(None)
            .map_err(ClientError::Unavailable)?;
        writer
            .set_write_timeout(None)
            .map_err(ClientError::Unavailable)?;
        Ok(Self {
            reader,
            writer,
            welcome,
        })
    }

    #[must_use]
    pub const fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// Sends one request and waits for its response.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Frame`] when the session breaks.
    pub fn request(&mut self, envelope: &RequestEnvelope) -> Result<Response, ClientError> {
        write_frame(&mut self.writer, envelope, DEFAULT_MAX_FRAME_BYTES)?;
        read_frame::<_, Response>(&mut self.reader, DEFAULT_MAX_FRAME_BYTES)?
            .ok_or(ClientError::Frame(FrameError::Truncated))
    }
}

fn unavailable(error: FrameError) -> ClientError {
    match error {
        FrameError::Io(error) => ClientError::Unavailable(error),
        error => ClientError::Frame(error),
    }
}

#[cfg(test)]
mod tests;
