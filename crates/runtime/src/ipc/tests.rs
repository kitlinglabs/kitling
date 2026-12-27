use super::{ClientError, ClientGone, Handler, IpcClient, IpcServer, ServerConfig};
use engine::operation::Actor;
use protocol::{
    framing::{Hello, ProtocolRange},
    request::{Request, RequestEnvelope},
    response::{ErrorBody, ErrorCode, Response},
};
use std::{os::unix::fs::PermissionsExt, path::Path, sync::Arc, time::Duration};

use crate::test_support::TestResult;

struct Echo;

impl Handler for Echo {
    fn accept(&self, library: Option<&Path>) -> Result<(), ErrorBody> {
        if library == Some(Path::new("/refused")) {
            Err(ErrorBody::new(ErrorCode::AppUnavailable, "not open"))
        } else {
            Ok(())
        }
    }

    fn handle(
        &self,
        library: Option<&Path>,
        envelope: RequestEnvelope,
        session: &Actor,
        _: ClientGone<'_>,
    ) -> Response {
        let actor = envelope
            .actor(session)
            .map_or_else(|error| error.message, |actor| actor.as_str().to_owned());
        Response::success(
            serde_json::json!({
                "actor": actor,
                "library": library.map(|library| library.display().to_string()),
            }),
            Some("etag-1".to_owned()),
        )
    }
}

#[test]
fn a_too_long_support_path_falls_back_to_a_short_private_path() {
    let temp = Path::new("/private/var/folders/xy/T");
    let short = Path::new("/Users/me/Library/Application Support/Kitling");
    assert_eq!(
        super::socket_path_for(short, temp),
        short.join("run").join("kitling.sock")
    );

    let long = Path::new("/Users/me").join("deeply-nested-folder-name".repeat(4));
    let fallback = super::socket_path_for(&long, temp);
    assert_eq!(fallback.parent(), Some(temp));
    let name = fallback
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    assert!(
        name.starts_with("kitling-")
            && std::path::Path::new(name)
                .extension()
                .is_some_and(|extension| extension == "sock"),
        "{name}"
    );
    assert!(fallback.as_os_str().len() < 104);
    assert_eq!(
        fallback,
        super::socket_path_for(&long, temp),
        "stable for one support directory"
    );
    assert_ne!(
        fallback,
        super::socket_path_for(&long.join("other"), temp),
        "distinct for another support directory"
    );
}

#[test]
fn a_session_round_trips_requests_over_a_private_socket() -> TestResult {
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("run").join("k.sock");
    let server = IpcServer::start(ServerConfig::new(socket.clone()), Arc::new(Echo))?;
    assert_eq!(
        std::fs::metadata(&socket)?.permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(socket.parent().ok_or("run dir")?)?
            .permissions()
            .mode()
            & 0o777,
        0o700
    );

    let hello = Hello {
        library: Some("/libraries/main".to_owned()),
        ..Hello::new(Some("agent:codex".to_owned()))
    };
    let mut client = IpcClient::connect(&socket, &hello)?;
    assert_eq!(client.welcome().actor, "agent:codex");
    for _ in 0..2 {
        let response = client.request(&RequestEnvelope::new(Request::LibraryStatus))?;
        assert!(response.ok);
        assert_eq!(response.etag.as_deref(), Some("etag-1"));
        let data = response.data.ok_or("data")?;
        assert_eq!(data["actor"], "agent:codex");
        assert_eq!(data["library"], "/libraries/main");
    }

    let refused = IpcClient::connect(
        &socket,
        &Hello {
            library: Some("/refused".to_owned()),
            ..Hello::new(None)
        },
    );
    assert!(matches!(
        refused,
        Err(ClientError::Refused(ErrorBody {
            code: ErrorCode::AppUnavailable,
            ..
        }))
    ));

    server.shutdown(Duration::from_secs(2));
    assert!(!socket.exists(), "shutdown removes the socket");
    assert!(matches!(
        IpcClient::connect(&socket, &Hello::new(None)),
        Err(ClientError::Unavailable(_))
    ));
    Ok(())
}

#[test]
fn a_client_without_a_common_protocol_version_is_refused() -> TestResult {
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("run").join("kitling.sock");
    let server = IpcServer::start(ServerConfig::new(socket.clone()), Arc::new(Echo))?;
    let hello = Hello {
        protocol: ProtocolRange {
            min: u32::MAX - 1,
            max: u32::MAX,
        },
        ..Hello::new(Some("cli:test".to_owned()))
    };
    let connected = IpcClient::connect(&socket, &hello);
    server.shutdown(Duration::from_secs(2));
    let Err(ClientError::Refused(refused)) = connected else {
        return Err("an unsupported protocol range was not refused".into());
    };
    assert_eq!(refused.code, ErrorCode::Usage, "{}", refused.message);
    assert!(
        refused.message.contains("no common protocol version"),
        "{}",
        refused.message
    );
    Ok(())
}

#[test]
fn a_stale_socket_is_replaced_but_a_live_one_is_not() -> TestResult {
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("run").join("k.sock");
    std::fs::create_dir_all(socket.parent().ok_or("run dir")?)?;
    std::fs::set_permissions(
        socket.parent().ok_or("run dir")?,
        std::fs::Permissions::from_mode(0o700),
    )?;
    let left_by_a_crashed_host = std::os::unix::net::UnixListener::bind(&socket)?;
    drop(left_by_a_crashed_host);
    assert!(socket.exists());

    let server = IpcServer::start(ServerConfig::new(socket.clone()), Arc::new(Echo))?;
    let second = IpcServer::start(ServerConfig::new(socket.clone()), Arc::new(Echo));
    assert_eq!(
        second.err().map(|error| error.kind()),
        Some(std::io::ErrorKind::AddrInUse)
    );
    assert!(IpcClient::connect(&socket, &Hello::new(None)).is_ok());
    server.shutdown(Duration::from_secs(2));
    Ok(())
}

#[test]
fn malformed_requests_get_usage_errors_and_the_session_continues() -> TestResult {
    use std::io::{BufRead, BufReader, Write};
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("run").join("k.sock");
    let server = IpcServer::start(ServerConfig::new(socket.clone()), Arc::new(Echo))?;
    let mut stream = std::os::unix::net::UnixStream::connect(&socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    writeln!(stream, "{}", serde_json::to_string(&Hello::new(None))?)?;
    reader.read_line(&mut line)?;
    assert!(line.contains("\"ok\":true"), "{line}");
    for frame in ["{\"schema\":\"kitling.cli/1\",\"op\":\"nope\"}", "not json"] {
        line.clear();
        writeln!(stream, "{frame}")?;
        reader.read_line(&mut line)?;
        let response: Response = serde_json::from_str(&line)?;
        assert_eq!(
            response.error.map(|error| error.code),
            Some(ErrorCode::Usage)
        );
    }
    line.clear();
    writeln!(
        stream,
        "{}",
        serde_json::to_string(&RequestEnvelope::new(Request::LibraryStatus))?
    )?;
    reader.read_line(&mut line)?;
    assert!(line.contains("\"ok\":true"), "{line}");
    drop(stream);
    server.shutdown(Duration::from_secs(2));
    Ok(())
}

#[test]
fn an_oversized_frame_is_refused_and_ends_the_session() -> TestResult {
    use protocol::framing::{DEFAULT_MAX_FRAME_BYTES, read_frame, write_frame};
    use std::io::Write as _;
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("run").join("k.sock");
    let server = IpcServer::start(ServerConfig::new(socket.clone()), Arc::new(Echo))?;
    let mut stream = std::os::unix::net::UnixStream::connect(&socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = std::io::BufReader::new(stream.try_clone()?);
    write_frame(&mut stream, &Hello::new(None), DEFAULT_MAX_FRAME_BYTES)?;
    let welcome: Option<Response> = read_frame(&mut reader, DEFAULT_MAX_FRAME_BYTES)?;
    assert!(welcome.is_some_and(|welcome| welcome.ok));

    let mut frame = vec![b' '; DEFAULT_MAX_FRAME_BYTES + 1];
    frame.push(b'\n');
    stream.write_all(&frame)?;
    let refused: Option<Response> = read_frame(&mut reader, DEFAULT_MAX_FRAME_BYTES)?;
    assert_eq!(
        refused.and_then(|refused| refused.error),
        Some(ErrorBody::new(
            ErrorCode::Usage,
            format!("frame exceeds the {DEFAULT_MAX_FRAME_BYTES}-byte limit"),
        ))
    );
    let after: Option<Response> = read_frame(&mut reader, DEFAULT_MAX_FRAME_BYTES)?;
    assert_eq!(after, None, "the host closes the session");
    assert!(
        IpcClient::connect(&socket, &Hello::new(None)).is_ok(),
        "only that session ends"
    );
    server.shutdown(Duration::from_secs(2));
    Ok(())
}

#[test]
fn a_session_over_the_limit_is_refused_as_busy() -> TestResult {
    use protocol::framing::{DEFAULT_MAX_FRAME_BYTES, read_frame};
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("run").join("k.sock");
    let config = ServerConfig {
        max_connections: 1,
        ..ServerConfig::new(socket.clone())
    };
    let server = IpcServer::start(config, Arc::new(Echo))?;
    let mut session = IpcClient::connect(&socket, &Hello::new(None))?;

    // The host answers before any hello, so this one sends none: a hello would race the close.
    let over = std::os::unix::net::UnixStream::connect(&socket)?;
    over.set_read_timeout(Some(Duration::from_secs(5)))?;
    let refused: Option<Response> =
        read_frame(&mut std::io::BufReader::new(over), DEFAULT_MAX_FRAME_BYTES)?;
    assert_eq!(
        refused.and_then(|refused| refused.error),
        Some(ErrorBody::new(
            ErrorCode::Busy,
            "the Kitling host is serving too many sessions",
        ))
    );
    assert!(
        session
            .request(&RequestEnvelope::new(Request::LibraryStatus))?
            .ok
    );
    drop(session);
    server.shutdown(Duration::from_secs(2));
    Ok(())
}

#[test]
fn a_host_directory_routes_real_requests_through_the_socket() -> TestResult {
    use crate::host::{Host, HostDirectory, LaneDriver};
    use crate::preferences::AgentWritePolicy;
    use crate::test_support::{TestLibrary, test_library};
    use harnesses::configuration::HarnessConfiguration;
    let (
        TestLibrary {
            folder: directory,
            library,
            ..
        },
        runtime,
    ) = test_library(HarnessConfiguration::default(), &[])?;
    let hosts = Arc::new(HostDirectory::default());
    hosts.insert(Arc::new(
        Host::new(Arc::new(runtime), LaneDriver::Inline).with_policy(|| AgentWritePolicy::Off),
    ));
    let socket = directory.path().join("run").join("k.sock");
    let server = IpcServer::start(ServerConfig::new(socket.clone()), hosts)?;
    let hello = Hello {
        library: Some(library.display().to_string()),
        ..Hello::new(Some("agent:test".to_owned()))
    };
    let mut client = IpcClient::connect(&socket, &hello)?;
    let status = client.request(&RequestEnvelope::new(Request::LibraryStatus))?;
    assert!(status.ok, "{status:?}");
    let refused = client.request(&RequestEnvelope::new(Request::ContextCreate {
        title: "Notes".into(),
        description: String::new(),
        project: None,
    }))?;
    assert_eq!(
        refused.error.map(|error| error.code),
        Some(ErrorCode::ApprovalDenied)
    );
    for widened in ["app", "cli:terminal"] {
        let escalated = client.request(&RequestEnvelope {
            actor: Some(widened.to_owned()),
            ..RequestEnvelope::new(Request::ContextCreate {
                title: "Escalated".into(),
                description: String::new(),
                project: None,
            })
        })?;
        assert_eq!(
            escalated.error.map(|error| error.code),
            Some(ErrorCode::ApprovalDenied),
            "an agent session cannot relabel a request as {widened}"
        );
    }
    let listed = client.request(&RequestEnvelope::new(Request::ContextList {
        query: String::new(),
        offset: 0,
        limit: 10,
    }))?;
    assert_eq!(
        listed.data.ok_or("data")?["total_count"],
        0,
        "no escalated write ran"
    );
    let other = directory.path().join("other");
    std::fs::create_dir_all(&other)?;
    assert!(matches!(
        IpcClient::connect(
            &socket,
            &Hello {
                library: Some(other.display().to_string()),
                ..Hello::new(None)
            }
        ),
        Err(ClientError::Refused(_))
    ));
    server.shutdown(Duration::from_secs(2));
    Ok(())
}

struct Stuck {
    entered: std::sync::mpsc::SyncSender<()>,
    release: std::sync::Mutex<Option<async_channel::Sender<()>>>,
    released: async_channel::Receiver<()>,
    returned: std::sync::atomic::AtomicBool,
}

impl Handler for Stuck {
    fn accept(&self, _: Option<&Path>) -> Result<(), ErrorBody> {
        Ok(())
    }

    fn handle(
        &self,
        _: Option<&Path>,
        _: RequestEnvelope,
        _: &Actor,
        _: ClientGone<'_>,
    ) -> Response {
        let _ = self.entered.send(());
        let _ = self.released.recv_blocking();
        self.returned
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Response::success(serde_json::json!({}), None)
    }

    fn interrupt(&self) {
        self.release
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
}

#[test]
fn shutdown_interrupts_and_joins_a_session_stuck_in_a_request() -> TestResult {
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("run").join("k.sock");
    let (entered, entered_receiver) = std::sync::mpsc::sync_channel(1);
    let (release, released) = async_channel::bounded(1);
    let handler = Arc::new(Stuck {
        entered,
        release: std::sync::Mutex::new(Some(release)),
        released,
        returned: std::sync::atomic::AtomicBool::new(false),
    });
    let server = IpcServer::start(ServerConfig::new(socket.clone()), handler.clone())?;
    let mut client = IpcClient::connect(&socket, &Hello::new(None))?;
    let request =
        std::thread::spawn(move || client.request(&RequestEnvelope::new(Request::LibraryStatus)));
    entered_receiver.recv_timeout(Duration::from_secs(5))?;

    // The interrupt fires at 80% of the drain and the join waits for the rest: a drain of
    // seconds leaves the stuck session room to finish on a loaded machine, and shutdown returns
    // within about the drain.
    let drain = Duration::from_secs(3);
    let started = std::time::Instant::now();
    server.shutdown(drain);
    assert!(
        started.elapsed() < drain + Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert!(
        handler.returned.load(std::sync::atomic::Ordering::SeqCst),
        "the interrupted session finished before shutdown returned"
    );
    let outcome = request.join().map_err(|_| "client thread panicked")?;
    assert!(
        matches!(outcome, Err(ClientError::Frame(_))),
        "the client sees its session closed: {outcome:?}"
    );
    Ok(())
}

#[test]
fn an_existing_socket_directory_must_already_be_private() -> TestResult {
    let directory = tempfile::tempdir()?;
    let shared = directory.path().join("shared");
    std::fs::create_dir_all(&shared)?;
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755))?;
    let refused = IpcServer::start(ServerConfig::new(shared.join("k.sock")), Arc::new(Echo));
    assert_eq!(
        refused.err().map(|error| error.kind()),
        Some(std::io::ErrorKind::PermissionDenied)
    );
    assert_eq!(
        std::fs::metadata(&shared)?.permissions().mode() & 0o777,
        0o755,
        "the host never changes a directory it did not create"
    );
    assert!(!shared.join("k.sock").exists());

    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o700))?;
    let server = IpcServer::start(ServerConfig::new(shared.join("k.sock")), Arc::new(Echo))?;
    server.shutdown(Duration::from_secs(1));
    Ok(())
}

#[test]
fn idle_sessions_time_out_and_free_their_slot() -> TestResult {
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("run").join("k.sock");
    let config = ServerConfig {
        max_connections: 1,
        idle_timeout: Duration::from_millis(50),
        ..ServerConfig::new(socket.clone())
    };
    let server = IpcServer::start(config, Arc::new(Echo))?;
    let mut idle = IpcClient::connect(&socket, &Hello::new(None))?;
    // Stay silent until the host closes the session: any request on `idle` would restart its
    // timer, so wait for the end of the stream instead.
    idle.reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut byte = [0_u8; 1];
    assert_eq!(
        std::io::Read::read(idle.reader.get_mut(), &mut byte)?,
        0,
        "the host closes the idle session"
    );
    // The session thread frees the slot just after closing the socket, so a connect can still
    // meet a busy refusal. The host writes `busy` and closes without reading the hello, so the
    // client sees either `Refused` or, when its hello write or read races the close,
    // `Unavailable`.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut next = loop {
        match IpcClient::connect(&socket, &Hello::new(None)) {
            Ok(client) => break client,
            Err(ClientError::Refused(_) | ClientError::Unavailable(_))
                if std::time::Instant::now() < deadline =>
            {
                std::thread::yield_now();
            }
            Err(error) => return Err(error.into()),
        }
    };
    let closed = idle.request(&RequestEnvelope::new(Request::LibraryStatus));
    assert!(
        matches!(closed, Err(ClientError::Frame(_))),
        "the idle session was closed: {closed:?}"
    );
    assert!(
        next.request(&RequestEnvelope::new(Request::LibraryStatus))?
            .ok
    );
    drop(next);
    server.shutdown(Duration::from_secs(1));
    Ok(())
}

#[test]
fn a_request_too_large_to_send_keeps_the_session() -> TestResult {
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("run").join("k.sock");
    let server = IpcServer::start(ServerConfig::new(socket.clone()), Arc::new(Echo))?;
    let mut client = IpcClient::connect(&socket, &Hello::new(None))?;
    let max_bytes = protocol::framing::DEFAULT_MAX_FRAME_BYTES;
    let refused = client.request(&RequestEnvelope::new(Request::PromptGet {
        id: "x".repeat(max_bytes),
    }));
    assert!(
        matches!(refused, Err(ClientError::TooLarge { max_bytes: limit }) if limit == max_bytes),
        "{refused:?}"
    );
    assert!(
        client
            .request(&RequestEnvelope::new(Request::LibraryStatus))?
            .ok
    );
    server.shutdown(Duration::from_secs(2));
    Ok(())
}

/// Answers once its client has gone, saying so on the channel.
struct WaitsForItsClient(std::sync::mpsc::Sender<&'static str>);

impl Handler for WaitsForItsClient {
    fn accept(&self, _: Option<&Path>) -> Result<(), ErrorBody> {
        Ok(())
    }

    fn handle(
        &self,
        _: Option<&Path>,
        _: RequestEnvelope,
        _: &Actor,
        gone: ClientGone<'_>,
    ) -> Response {
        let connected = !gone();
        let _ = self.0.send(if connected { "waiting" } else { "gone" });
        while !gone() {
            std::thread::yield_now();
        }
        let _ = self.0.send("stopped");
        Response::success(serde_json::json!({}), None)
    }
}

#[test]
fn hanging_up_ends_the_request_on_both_sides() -> TestResult {
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("run").join("k.sock");
    let (sender, said) = std::sync::mpsc::channel();
    let server = IpcServer::start(
        ServerConfig::new(socket.clone()),
        Arc::new(WaitsForItsClient(sender)),
    )?;
    let mut client = IpcClient::connect(&socket, &Hello::new(None))?;
    let hangup = client.hangup()?;
    let request =
        std::thread::spawn(move || client.request(&RequestEnvelope::new(Request::LibraryStatus)));
    let within = Duration::from_secs(10);
    assert_eq!(said.recv_timeout(within)?, "waiting");
    hangup.hang_up();
    assert_eq!(said.recv_timeout(within)?, "stopped");
    let answer = request.join().map_err(|_| "the client panicked")?;
    assert!(matches!(answer, Err(ClientError::Frame(_))));
    server.shutdown(Duration::from_secs(2));
    Ok(())
}

/// Panics while it accepts a session for `/panics` and while it answers a session for any other.
struct Panics;

impl Handler for Panics {
    fn accept(&self, library: Option<&Path>) -> Result<(), ErrorBody> {
        assert_ne!(library, Some(Path::new("/panics")), "injected accept panic");
        Ok(())
    }

    fn handle(
        &self,
        _: Option<&Path>,
        _: RequestEnvelope,
        _: &Actor,
        _: ClientGone<'_>,
    ) -> Response {
        panic!("injected request panic");
    }
}

#[test]
fn a_panicking_request_is_answered_and_gives_its_place_back() -> TestResult {
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("run").join("k.sock");
    let config = ServerConfig {
        max_connections: 1,
        ..ServerConfig::new(socket.clone())
    };
    let server = IpcServer::start(config, Arc::new(Panics))?;

    let mut client = IpcClient::connect(&socket, &Hello::new(None))?;
    let answer = client.request(&RequestEnvelope::new(Request::LibraryStatus))?;
    assert_eq!(
        answer.error.map(|error| error.code),
        Some(ErrorCode::Internal)
    );
    drop(client);
    assert!(
        server
            .connections
            .wait_until_idle(std::time::Instant::now() + Duration::from_secs(20))
    );

    let ended = IpcClient::connect(
        &socket,
        &Hello {
            library: Some("/panics".to_owned()),
            ..Hello::new(None)
        },
    );
    assert!(
        !matches!(ended, Err(ClientError::Refused(_))) && ended.is_err(),
        "the session ends with its thread"
    );
    assert!(
        server
            .connections
            .wait_until_idle(std::time::Instant::now() + Duration::from_secs(20)),
        "the one place is free again"
    );
    server.shutdown(Duration::from_secs(2));
    Ok(())
}

#[test]
fn a_server_stops_without_its_socket_file_and_leaves_another_hosts() -> TestResult {
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("run").join("k.sock");
    let server = IpcServer::start(ServerConfig::new(socket.clone()), Arc::new(Echo))?;
    std::fs::remove_file(&socket)?;
    let other = IpcServer::start(ServerConfig::new(socket.clone()), Arc::new(Echo))?;

    let (stopped, done) = std::sync::mpsc::channel();
    // Not joined: a server that never stops fails the wait below instead of hanging the test.
    std::thread::spawn(move || {
        server.shutdown(Duration::from_millis(500));
        let _ = stopped.send(());
    });
    done.recv_timeout(Duration::from_secs(20))?;

    let mut client = IpcClient::connect(&socket, &Hello::new(None))?;
    assert!(
        client
            .request(&RequestEnvelope::new(Request::LibraryStatus))?
            .ok,
        "the other host still answers"
    );
    other.shutdown(Duration::from_secs(2));
    assert!(!socket.exists());
    Ok(())
}
