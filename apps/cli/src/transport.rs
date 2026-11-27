//! How a request reaches the Library: the running app's socket, else an in-process runtime.

use engine::operation::Actor;
use protocol::{
    framing::Hello,
    request::RequestEnvelope,
    response::{ErrorBody, ErrorCode, Response},
};
use runtime::{
    host::{Host, LaneDriver},
    ipc::{ClientError, IpcClient, default_socket_path},
    library::LibraryRuntime,
    owner::{AlreadyOwned, OpenLibraryError, OwnedLibrary, RuntimeOwner},
    preferences::load_harness_configuration,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Where and as whom requests run.
#[derive(Clone, Debug)]
pub struct Target {
    pub library: PathBuf,
    pub actor: Actor,
    pub require_app: bool,
    /// The Library was named with `--library`: a scratch Library keeps its git cache under
    /// its own folder and never touches the support folder's.
    pub explicit_library: bool,
}

/// An open route to the Library.
pub enum Transport {
    /// A session with the running app, which executes through its own write FIFO.
    App(IpcClient),
    /// This process owns the Library for the lifetime of the transport: the host's runtime
    /// holds the ownership lock.
    InProcess { host: Box<Host> },
}

impl Transport {
    /// Connects to the app when it serves `target.library`; otherwise, unless the app is
    /// required, takes ownership of the Library and runs requests in this process.
    ///
    /// # Errors
    ///
    /// Returns `app_unavailable` when the app is required but unreachable, `busy` when another
    /// process owns the Library without serving it, and `internal` when it cannot be opened.
    pub fn open(target: &Target) -> Result<Self, ErrorBody> {
        let hello = Hello {
            library: Some(target.library.display().to_string()),
            ..Hello::new(Some(target.actor.as_str().to_owned()))
        };
        let unavailable = match default_socket_path() {
            Some(socket) => match IpcClient::connect(&socket, &hello) {
                Ok(client) => return Ok(Self::App(client)),
                Err(ClientError::Refused(refused)) if refused.code != ErrorCode::AppUnavailable => {
                    return Err(refused);
                }
                Err(unreachable) => unreachable.to_string(),
            },
            None => "no Kitling support directory exists for this user".to_owned(),
        };
        if target.require_app {
            return Err(ErrorBody::new(ErrorCode::AppUnavailable, unavailable));
        }
        Self::in_process(&target.library, target.explicit_library)
    }

    fn in_process(library: &Path, explicit_library: bool) -> Result<Self, ErrorBody> {
        let OwnedLibrary { location, owner } =
            RuntimeOwner::open(library).map_err(|failure| match failure {
                OpenLibraryError::Owned(AlreadyOwned::Held { .. }) => ErrorBody::new(
                    ErrorCode::Busy,
                    format!(
                        "the Library at {} is open in another Kitling process that is not \
                         serving the CLI; quit it or open this Library in the Kitling app, then \
                         retry",
                        library.display()
                    ),
                ),
                OpenLibraryError::Owned(failure) => {
                    ErrorBody::new(ErrorCode::Internal, failure.to_string())
                }
                OpenLibraryError::Library(failure) => ErrorBody::new(
                    ErrorCode::Internal,
                    format!(
                        "could not open the Library at {}: {failure}",
                        library.display()
                    ),
                ),
            })?;
        // A saved but unreadable Harness preference must not widen automatic delivery.
        let harness_configuration = load_harness_configuration()
            .map_err(|failure| ErrorBody::new(ErrorCode::Internal, failure.to_string()))?;
        let runtime = LibraryRuntime::open(
            location,
            harness_configuration,
            runtime::preferences::process_harness_environment(),
        )
        .map_err(|failure| ErrorBody::new(ErrorCode::Internal, failure.to_string()))?;
        let git = runtime::git::sources::GitSources::new(
            explicit_library.then(|| runtime::git::cache_directory(library)),
        );
        Ok(Self::InProcess {
            host: Box::new(
                Host::new(Arc::new(runtime.with_owner(owner)), LaneDriver::Inline)
                    .with_git_sources(Arc::new(git)),
            ),
        })
    }

    /// Sends one request on behalf of `actor`.
    pub fn send(&mut self, mut envelope: RequestEnvelope, actor: &Actor) -> Response {
        envelope.actor = Some(actor.as_str().to_owned());
        match self {
            Self::App(client) => client.request(&envelope).unwrap_or_else(|failure| {
                Response::failure(
                    ErrorBody::new(ErrorCode::AppUnavailable, failure.to_string()),
                    None,
                )
            }),
            Self::InProcess { host } => host.handle_as(envelope, actor),
        }
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        if let Self::InProcess { host } = self {
            host.close();
        }
    }
}
