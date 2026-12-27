//! How a request reaches the Library: the running app's socket, else an in-process runtime.

use engine::operation::Actor;
use protocol::{
    framing::Hello,
    request::RequestEnvelope,
    response::{ErrorBody, ErrorCode, Response},
};
use runtime::{
    harness_host::HarnessHost,
    host::{Host, LaneDriver},
    ipc::{ClientError, Hangup, IpcClient, default_socket_path},
    owner::{AlreadyOwned, OpenLibraryError, OwnedLibrary, RuntimeOwner},
    preferences::load_harness_configuration,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Debug)]
pub struct Target {
    pub library: PathBuf,
    pub actor: Actor,
    pub require_app: bool,
    /// The Library was named with `--library`: a scratch Library keeps its git cache under
    /// its own folder and never touches the support folder's.
    pub explicit_library: bool,
}

pub enum Transport {
    App(IpcClient),
    InProcess { host: Box<Host> },
}

impl Transport {
    /// Connects to the app when it serves `target.library`; otherwise, unless the app is
    /// required, takes ownership of the Library and runs requests in this process.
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
        let harness_host = HarnessHost::process(harness_configuration);
        // Only the app can ask which folder to use, so a changed one gets nothing from here.
        let _held = harness_host.hold_changed_target_roots(&location.root);
        let runtime = harness_host
            .open_library(location)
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

    /// Ends the session with the app from another thread; `None` when requests run in process.
    pub fn hangup(&self) -> Option<Hangup> {
        match self {
            Self::App(client) => client.hangup().ok(),
            Self::InProcess { .. } => None,
        }
    }

    pub fn send(&mut self, mut envelope: RequestEnvelope, actor: &Actor) -> Response {
        envelope.actor = Some(actor.as_str().to_owned());
        match self {
            Self::App(client) => client.request(&envelope).unwrap_or_else(|failure| {
                let code = match failure {
                    ClientError::TooLarge { .. } => ErrorCode::Usage,
                    _ => ErrorCode::AppUnavailable,
                };
                Response::failure(ErrorBody::new(code, failure.to_string()), None)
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
