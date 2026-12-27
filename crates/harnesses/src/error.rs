use std::path::PathBuf;

/// Failures are intentionally explicit at every trust boundary.
#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    #[error("unsafe relative path: {0}")]
    UnsafeRelativePath(String),
    #[error("path {path} escapes its allowed root {root}")]
    PathEscapesRoot { root: PathBuf, path: PathBuf },
    #[error("the allowed root is not an absolute directory: {0}")]
    InvalidRoot(PathBuf),
    #[error("symbolic links are not allowed in target paths: {0}")]
    SymbolicLink(PathBuf),
    #[error("too many links to follow: {0}")]
    TooManyLinks(PathBuf),
    #[error("a link leads into another harness's folder of the Project: {0}")]
    SharedTargetFolder(PathBuf),
    #[error("{reader} reads {owner}'s folder, but needs a different format")]
    SharedFolderFormat { reader: String, owner: String },
    #[error("{reader} reads {owner}'s folder, so add it to {owner} first")]
    SharedFolderOwnerMissing { reader: String, owner: String },
    #[error("special files are not allowed in target paths: {0}")]
    SpecialFile(PathBuf),
    #[error("a non-directory blocks target path creation: {0}")]
    NonDirectoryAncestor(PathBuf),
    #[error("the target shape conflicts with the rendered artifact: {0}")]
    TargetShape(PathBuf),
    #[error("the observed target artifact contains too many files: {0}")]
    TargetPreviewTooManyFiles(usize),
    #[error("the observed target artifact file exceeds the read limit: {0}")]
    TargetPreviewFileTooLarge(PathBuf),
    #[error("the observed target artifact exceeds the total read limit")]
    TargetPreviewTooLarge,
    #[error("the selected harness target is unavailable: {0}")]
    TargetUnavailable(String),
    #[error("resource kind {kind} is unsupported by harness {harness}")]
    UnsupportedResourceKind { harness: String, kind: String },
    /// The plugin's name makes the item's longer than harnesses accept; Kitling never cuts it.
    #[error(
        "{name} is longer than {max} characters, so it is not delivered. Use a shorter name.",
        max = crate::delivered_name::MAX_DELIVERED_NAME
    )]
    DeliveredNameTooLong { name: String },
    /// The person's own folder or file has the name this item would be delivered under.
    #[error("{0} already has this name and holds other content")]
    NameTaken(PathBuf),
    /// The copy an earlier Kitling delivered under another name was edited: its edit is taken in
    /// before the item moves.
    #[error("{0} was edited and is not replaced yet")]
    FormerCopyEdited(PathBuf),
    /// An earlier Kitling's plugin folder is where this item goes now, and still holds others.
    #[error("{0} still holds copies an earlier Kitling delivered")]
    FormerFolderInTheWay(PathBuf),
    #[error(
        "the permissions in {0} cannot be read or left out, so it is not delivered until approved"
    )]
    PermissionsUnreadable(String),
    /// Writing the file anyway could leave one the harness ignores, and with it the limit on who
    /// may run the item.
    #[error("the run settings in {0} can't be changed safely, so it is not delivered")]
    RunSettingsUnwritable(String),
    #[error("the rendered bundle contains no files")]
    EmptyBundle,
    /// A folder of the bundle is shaped like a git repository; it is never delivered.
    #[error("a folder looks like a git repository, so it is not delivered: {0}")]
    RepositoryShaped(String),
    #[error("a file artifact must contain exactly one rendered file")]
    InvalidFileBundle,
    #[error("duplicate rendered target path: {0}")]
    DuplicateTargetPath(String),
    #[error("the rendered resource changed after the plan was created")]
    RenderedResourceChanged,
    #[error("the source changed while it was being observed: {0}")]
    SourceChanged(PathBuf),
    #[error(
        "Shared source {path} requires incompatible representations for {harness:?} and {conflicting_harness:?} in {relative_path}"
    )]
    IncompatibleSharedSource {
        path: String,
        harness: domain::harness::HarnessId,
        conflicting_harness: domain::harness::HarnessId,
        relative_path: String,
    },
    #[error("the target changed after the plan was created: {0}")]
    TargetChanged(PathBuf),
    #[error("{} already has other content", path.display())]
    InstructionFileTaken { path: PathBuf },
    /// The path holds files git tracks in a Project's repository, and the version to write is
    /// not one the person saved in Kitling: Kitling never changes committed files on its own.
    #[error("This file is committed to the repository")]
    CommittedFile { path: PathBuf },
    #[error("the installation receipt does not belong to this target")]
    ReceiptTargetMismatch,
    #[error("the installation contains modified, missing, or unknown bytes: {0}")]
    UnsafeRemoval(PathBuf),
    #[error("a transaction sidecar already exists and cannot be replaced safely: {0}")]
    TransactionSidecarExists(PathBuf),
    #[error("invalid transaction journal: {0}")]
    InvalidJournal(PathBuf),
    #[error("failed to serialize transaction metadata: {0}")]
    JournalSerialization(#[from] serde_json::Error),
    #[error("invalid identity: {0}")]
    InvalidIdentity(#[from] domain::errors::ValidationError),
    #[error("filesystem operation failed at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl HarnessError {
    /// Whether a removal stopped because the user changed or added files in Kitling's copy,
    /// which leaves the copy in place as theirs.
    #[must_use]
    pub const fn is_users_change(&self) -> bool {
        matches!(self, Self::UnsafeRemoval(_) | Self::TargetChanged(_))
    }
}

pub type Result<T> = std::result::Result<T, HarnessError>;

pub(crate) trait IoContext<T> {
    fn at(self, path: impl Into<PathBuf>) -> Result<T>;
}

impl<T> IoContext<T> for std::io::Result<T> {
    fn at(self, path: impl Into<PathBuf>) -> Result<T> {
        let path = path.into();
        self.map_err(|source| HarnessError::Io { path, source })
    }
}
