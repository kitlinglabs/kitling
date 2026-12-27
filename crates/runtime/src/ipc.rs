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
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const SOCKET_FILE_NAME: &str = "kitling.sock";

pub const DEFAULT_MAX_CONNECTIONS: usize = 16;

pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);

pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_mins(1);

pub const SESSION_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

const MAX_ACCEPT_BACKOFF: Duration = Duration::from_secs(1);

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

/// Whether the client of a request closed its session, so nobody reads the answer. A request that
/// waits or drafts asks now and then, and stops.
pub type ClientGone<'a> = &'a (dyn Fn() -> bool + Sync);

/// How often a request that waits asks [`ClientGone`].
pub const CLIENT_GONE_POLL: Duration = Duration::from_millis(250);

pub trait Handler: Send + Sync + 'static {
    fn accept(&self, library: Option<&Path>) -> Result<(), ErrorBody>;

    /// Handles one request of an accepted session; `library` is the session's, resolved
    /// (`std::fs::canonicalize`) once when the session opened.
    fn handle(
        &self,
        library: Option<&Path>,
        envelope: RequestEnvelope,
        session: &Actor,
        gone: ClientGone<'_>,
    ) -> Response;

    fn interrupt(&self) {}
}

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub socket_path: PathBuf,
    pub max_connections: usize,
    pub idle_timeout: Duration,
}

impl ServerConfig {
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
    idle: std::sync::Condvar,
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

    fn remove_stream(&self, id: u64) {
        let mut streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        streams.remove(&id);
        if streams.is_empty() {
            self.idle.notify_all();
        }
    }

    fn wait_until_idle(&self, deadline: Instant) -> bool {
        let mut streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        while !streams.is_empty() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (guard, timeout) = self
                .idle
                .wait_timeout(streams, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            streams = guard;
            if timeout.timed_out() && !streams.is_empty() {
                return false;
            }
        }
        true
    }
}

/// A session's place among [`Connections`], given back when its thread ends, even by a panic.
struct Session {
    connections: Arc<Connections>,
    id: u64,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.connections.remove_stream(self.id);
    }
}

pub struct IpcServer {
    socket_path: PathBuf,
    /// The device and inode of the socket this server bound: another host's at the same path is
    /// left alone.
    socket_id: (u64, u64),
    /// Dropping it ends the accept loop, even once the socket's path is gone.
    accepting: Option<UnixStream>,
    accept_thread: Option<JoinHandle<()>>,
    connections: Arc<Connections>,
    handler: Arc<dyn Handler>,
}

impl IpcServer {
    pub fn start(config: ServerConfig, handler: Arc<dyn Handler>) -> io::Result<Self> {
        let (listener, socket_id) = bind(&config.socket_path)?;
        // A client can go away between the wait and the accept, which must not block then.
        listener.set_nonblocking(true)?;
        let (accepting, stopped) = UnixStream::pair()?;
        let connections = Arc::new(Connections::default());
        let accept_thread = {
            let connections = Arc::clone(&connections);
            let handler = Arc::clone(&handler);
            let limits = SessionLimits {
                max_connections: config.max_connections.max(1),
                idle_timeout: config.idle_timeout,
            };
            thread::Builder::new()
                .name("kitling-ipc-accept".to_owned())
                .spawn(move || accept_loop(&listener, &stopped, &connections, &handler, limits))?
        };
        Ok(Self {
            socket_path: config.socket_path,
            socket_id,
            accepting: Some(accepting),
            accept_thread: Some(accept_thread),
            connections,
            handler,
        })
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Stops accepting, removes the socket, lets in-flight requests finish (one that waits or
    /// drafts stops, as when its client goes away), and closes idle sessions. After most of `drain`, sessions still handling a request are signalled: their
    /// streams are closed and the handler is interrupted. Session threads are joined within
    /// `drain`; one whose handler ignores the interrupt is left to exit on its own.
    pub fn shutdown(mut self, drain: Duration) {
        self.stop(drain);
    }

    fn stop(&mut self, drain: Duration) {
        let Some(accepting) = self.accepting.take() else {
            return;
        };
        let started = Instant::now();
        drop(accepting);
        if let Some(accept) = self.accept_thread.take() {
            let _ = accept.join();
        }
        if fs::symlink_metadata(&self.socket_path)
            .is_ok_and(|metadata| file_id(&metadata) == self.socket_id)
        {
            let _ = fs::remove_file(&self.socket_path);
        }
        // Closing the read half ends idle sessions at their next read; a request already being
        // handled still writes its response.
        self.close_streams(std::net::Shutdown::Read);
        let join_deadline = started + drain;
        let drain_deadline = started + drain.mul_f32(0.8);
        if !self.connections.wait_until_idle(drain_deadline) {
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

fn file_id(metadata: &fs::Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

/// Readies the socket directory, clears a stale socket, and binds a 0600 socket, returned with
/// its [`file_id`].
///
/// The directory must be private ([`crate::private_fs::private_directory`]).
fn bind(path: &Path) -> io::Result<(UnixListener, (u64, u64))> {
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
    let socket = fs::symlink_metadata(path)?;
    if socket.uid() != metadata.uid() {
        drop(listener);
        let _ = fs::remove_file(path);
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is owned by another user", directory.display()),
        ));
    }
    Ok((listener, file_id(&socket)))
}

#[derive(Clone, Copy)]
struct SessionLimits {
    max_connections: usize,
    idle_timeout: Duration,
}

/// The next client; `None` once `stopped`'s other end is dropped.
fn next_client(listener: &UnixListener, stopped: &UnixStream) -> Option<io::Result<UnixStream>> {
    use rustix::event::{PollFd, PollFlags, poll};
    let mut waiting = [
        PollFd::new(stopped, PollFlags::IN),
        PollFd::new(listener, PollFlags::IN),
    ];
    if let Err(error) = poll(&mut waiting, None) {
        return Some(Err(error.into()));
    }
    if !waiting[0].revents().is_empty() {
        return None;
    }
    Some(listener.accept().and_then(|(stream, _)| {
        // macOS hands the listener's non-blocking mode on to its clients.
        stream.set_nonblocking(false)?;
        Ok(stream)
    }))
}

fn accept_loop(
    listener: &UnixListener,
    stopped: &UnixStream,
    connections: &Arc<Connections>,
    handler: &Arc<dyn Handler>,
    limits: SessionLimits,
) {
    let mut backoff = Duration::ZERO;
    while let Some(client) = next_client(listener, stopped) {
        let stream = match client {
            Ok(stream) => {
                backoff = Duration::ZERO;
                stream
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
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
        let session = Session {
            connections: Arc::clone(connections),
            id,
        };
        let handler = Arc::clone(handler);
        let spawned = thread::Builder::new()
            .name("kitling-ipc-session".to_owned())
            .spawn(move || {
                let _session = session;
                if let Err(error) = serve(stream, handler.as_ref(), limits.idle_timeout) {
                    tracing::debug!(%error, "kitling socket session ended with an error");
                }
            });
        let mut threads = connections
            .threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        threads.retain(|thread| !thread.is_finished());
        match spawned {
            Ok(thread) => threads.push(thread),
            Err(error) => tracing::warn!(%error, "could not start a kitling socket session"),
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
            Ok(envelope) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                handler.handle(library.as_deref(), envelope, &session, &|| {
                    hung_up(reader.get_ref())
                })
            }))
            .unwrap_or_else(|_| {
                Response::failure(
                    ErrorBody::new(
                        ErrorCode::Internal,
                        "Kitling hit an unexpected problem with this request",
                    ),
                    None,
                )
            }),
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

fn hung_up(stream: &UnixStream) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    // macOS reports a hangup only to a poll that also asks for input.
    let mut waiting = [PollFd::new(stream, PollFlags::IN)];
    poll(&mut waiting, Some(&Timespec::default())).is_ok()
        && waiting[0].revents().contains(PollFlags::HUP)
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("the Kitling app is not reachable: {0}")]
    Unavailable(#[source] io::Error),
    #[error("the Kitling app refused the session: {}", .0.message)]
    Refused(ErrorBody),
    #[error("the Kitling app session failed: {0}")]
    Frame(#[from] FrameError),
    /// The session is still good: nothing was sent.
    #[error(
        "this is more than the {} MB the Kitling app takes at once; send it in smaller parts",
        max_bytes / (1024 * 1024)
    )]
    TooLarge { max_bytes: usize },
}

pub struct IpcClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    welcome: Welcome,
}

/// Ends an [`IpcClient`]'s session from another thread: its request in flight fails, and the
/// host stops waiting or drafting for it.
pub struct Hangup(UnixStream);

impl Hangup {
    pub fn hang_up(&self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}

impl IpcClient {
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

    pub fn hangup(&self) -> io::Result<Hangup> {
        self.writer.try_clone().map(Hangup)
    }

    pub fn request(&mut self, envelope: &RequestEnvelope) -> Result<Response, ClientError> {
        write_frame(&mut self.writer, envelope, DEFAULT_MAX_FRAME_BYTES).map_err(|error| {
            match error {
                FrameError::TooLarge { max_bytes } => ClientError::TooLarge { max_bytes },
                error => ClientError::Frame(error),
            }
        })?;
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
