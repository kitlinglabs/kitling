//! Context Collection and Document commands and storage ports.
//!
//! This boundary deliberately does not know about an agent runtime or a model provider. It
//! exposes transport-neutral commands and optimistic mutations for process-owned Library
//! coordination while storage remains responsible for `SQLite` and filesystem policy.

#![allow(clippy::missing_errors_doc)]

use std::error::Error;
use std::fmt::Write as _;
use std::path::Path;

use crate::content::{ContentPageRequest, ContentPrecondition};
use crate::operation::Actor;
use domain::content_proposal::{ContentProposal, ContextSave};
use domain::digest::sha256_hex;
use domain::prompt_context::{
    ContentFormat, ContextCollection, ContextCollectionSummary, ContextDocument,
    ContextDocumentSummary, ContextFileStatus,
};
use domain::tokens::approximate_tokens;

/// A bounded Context Collection list response.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextCollectionPage {
    pub offset: usize,
    pub limit: usize,
    pub query: String,
    pub total_count: usize,
    pub entries: Vec<ContextCollectionSummary>,
}

/// A bounded page request for Context Document summaries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextDocumentPageRequest {
    pub collection_id: String,
    pub offset: usize,
    pub limit: usize,
    pub query: String,
}

impl ContextDocumentPageRequest {
    /// Creates a bounded request, clamping the page size to the engine limit.
    #[must_use]
    pub fn new(
        collection_id: impl Into<String>,
        offset: usize,
        limit: usize,
        query: impl Into<String>,
    ) -> Self {
        Self {
            collection_id: collection_id.into(),
            offset,
            limit: limit.clamp(1, ContentPageRequest::MAX_LIMIT),
            query: query.into(),
        }
    }
}

/// A bounded page of Context Document summaries for one collection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextDocumentPage {
    pub collection_id: String,
    pub offset: usize,
    pub limit: usize,
    pub query: String,
    pub total_count: usize,
    pub entries: Vec<ContextDocumentSummary>,
}

/// What an update does to a Context's Project.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ProjectChange {
    /// Keeps the current Project.
    #[default]
    Keep,
    /// Leaves the Context without a Project.
    Clear,
    /// Moves the Context to this Project, by id, name, or folder.
    Set(String),
}

/// Mutations understood by the Context application port.
#[allow(clippy::large_enum_variant)] // One mutation at a time, moved once; boxing buys nothing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextMutation {
    CreateCollection {
        title: String,
        description: String,
        /// The Project whose folder file references are relative to.
        project_id: Option<String>,
    },
    UpdateCollection {
        id: String,
        title: String,
        description: String,
        project_id: ProjectChange,
        expected_updated_at: String,
    },
    /// Deletes a collection and its documents only while its `updated_at` still matches.
    DeleteCollection {
        id: String,
        expected_updated_at: String,
    },
    CreateDocumentFromName {
        collection_id: String,
        name: String,
    },
    CreateDocument {
        collection_id: String,
        relative_path: String,
        name: String,
        description: String,
        content_format: ContentFormat,
        body: String,
    },
    UpdateDocument {
        id: String,
        relative_path: String,
        name: String,
        description: String,
        content_format: ContentFormat,
        body: String,
        expected: ContentPrecondition,
    },
    /// Deletes a document only while its digest and `updated_at` still match.
    DeleteDocument {
        id: String,
        expected: ContentPrecondition,
    },
    /// Adds a reference to a file in the Context's Project folder, recording its digest.
    AddFile {
        collection_id: String,
        path: String,
    },
    /// Removes a file reference.
    RemoveFile {
        id: String,
    },
    /// Records a referenced file's current digest, so it reads as current again.
    MarkFileCurrent {
        id: String,
    },
    /// Applies one save atomically. An existing Context must still have `expected_updated_at`
    /// when one is given.
    Save {
        save: ContextSave,
        expected_updated_at: Option<String>,
    },
    /// Applies `save`, as `Save` would: agents change Contexts directly. `if_match` is the etag
    /// the agent read; without one an existing Context is saved as it is now. `proposal_id` is
    /// ignored; it is kept so earlier callers still parse.
    Propose {
        save: ContextSave,
        if_match: Option<String>,
        proposal_id: Option<String>,
    },
    /// Removes a waiting request without applying it: Don't allow for the tools an agent's
    /// change asked for, or Dismiss on a proposed source or a trust request.
    DismissProposal {
        id: String,
    },
    /// Stores a trust grant asked for from the command line as a `trust` proposal for the user
    /// to approve in the app. `request` is the serialized protocol request; `title` its plain
    /// summary.
    ProposeTrust {
        title: String,
        request: String,
    },
    /// Stores an upstream source an agent or the command line proposed as a `source` proposal:
    /// URL, reference, path, and actor. It fetches nothing; accepting it in the app opens the
    /// install preview and never installs.
    ProposeSource {
        source: domain::upstream::ProposedSource,
    },
}

/// Read operations understood by the Context application port.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextCommand {
    ReadCollections(ContentPageRequest),
    ReadDocuments(ContextDocumentPageRequest),
    /// Reads a collection by its id or slug.
    ReadCollection {
        id: String,
    },
    ReadDocument {
        id: String,
    },
    /// Renders a collection, by id or slug, into the text that loads it into a session.
    Render {
        id: String,
    },
    /// Lists Prompt and Context proposals, newest first.
    ReadProposals {
        limit: usize,
    },
    /// Reads one Prompt or Context proposal.
    ReadProposal {
        id: String,
    },
}

/// Result of one Context command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextCommandResult {
    Collections(ContextCollectionPage),
    Documents(ContextDocumentPage),
    Collection(ContextCollection),
    Document(ContextDocument),
    Rendered(RenderedContext),
    Proposals(Vec<ContentProposal>),
    Proposal(ContentProposal),
}

/// Result of one Context mutation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextMutationOutcome {
    Collection(ContextCollection),
    Document(ContextDocument),
    CollectionConflict(ContextCollection),
    DocumentConflict(ContextDocument),
    Proposed(Box<ContentProposal>),
    Deleted,
}

/// Storage/application port for Context Collections and Documents.
pub trait ContextApplication: Send {
    type Error: Error + Send + Sync + 'static;

    fn read_context_collections(
        &mut self,
        request: &ContentPageRequest,
    ) -> Result<ContextCollectionPage, Self::Error>;

    fn read_context_documents(
        &mut self,
        request: &ContextDocumentPageRequest,
    ) -> Result<ContextDocumentPage, Self::Error>;

    fn read_context_collection(&mut self, id: &str) -> Result<ContextCollection, Self::Error>;

    fn read_context_document(&mut self, id: &str) -> Result<ContextDocument, Self::Error>;

    /// Renders a collection, by id or slug, reading its file references from disk.
    fn render_context(&mut self, id: &str) -> Result<RenderedContext, Self::Error>;

    /// Lists Prompt and Context proposals, newest first.
    fn read_content_proposals(&mut self, limit: usize)
    -> Result<Vec<ContentProposal>, Self::Error>;

    /// Reads one Prompt or Context proposal.
    fn read_content_proposal(&mut self, id: &str) -> Result<ContentProposal, Self::Error>;

    /// Applies one mutation, recording it in the durable operation ledger as `actor`.
    fn mutate_context(
        &mut self,
        mutation: &ContextMutation,
        actor: &Actor,
    ) -> Result<ContextMutationOutcome, Self::Error>;
}

/// Executes a read-only Context command against a storage-backed application.
pub fn execute_context_command<B: ContextApplication>(
    backend: &mut B,
    command: ContextCommand,
) -> Result<ContextCommandResult, B::Error> {
    match command {
        ContextCommand::ReadCollections(request) => backend
            .read_context_collections(&request)
            .map(ContextCommandResult::Collections),
        ContextCommand::ReadDocuments(request) => backend
            .read_context_documents(&request)
            .map(ContextCommandResult::Documents),
        ContextCommand::ReadCollection { id } => backend
            .read_context_collection(&id)
            .map(ContextCommandResult::Collection),
        ContextCommand::ReadDocument { id } => backend
            .read_context_document(&id)
            .map(ContextCommandResult::Document),
        ContextCommand::Render { id } => backend
            .render_context(&id)
            .map(ContextCommandResult::Rendered),
        ContextCommand::ReadProposals { limit } => backend
            .read_content_proposals(limit)
            .map(ContextCommandResult::Proposals),
        ContextCommand::ReadProposal { id } => backend
            .read_content_proposal(&id)
            .map(ContextCommandResult::Proposal),
    }
}

/// What reading a referenced file found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextFileRead {
    Text { content: String, digest: String },
    NotText { digest: String },
    Missing,
}

impl ContextFileRead {
    /// The digest a reference records for this read, if the file exists.
    #[must_use]
    pub fn digest(&self) -> Option<&str> {
        match self {
            Self::Text { digest, .. } | Self::NotText { digest } => Some(digest),
            Self::Missing => None,
        }
    }

    /// Approximate tokens the file adds when loaded; a non-text or missing file adds none.
    #[must_use]
    pub fn token_count(&self) -> u64 {
        match self {
            Self::Text { content, .. } => approximate_tokens(content),
            Self::NotText { .. } | Self::Missing => 0,
        }
    }

    /// How the file compares with the digest recorded for it.
    #[must_use]
    pub fn status(&self, recorded_digest: &str) -> ContextFileStatus {
        match self {
            Self::Missing => ContextFileStatus::Missing,
            Self::NotText { .. } => ContextFileStatus::NotText,
            Self::Text { digest, .. } if digest == recorded_digest => ContextFileStatus::Current,
            Self::Text { .. } => ContextFileStatus::Changed,
        }
    }
}

/// Reads the file at `path` inside `root`. A path that leaves `root`, including through a
/// symbolic link, reads as missing, as does anything that is not a regular file.
#[must_use]
pub fn read_context_file(root: &Path, path: &str) -> ContextFileRead {
    let Ok(root) = root.canonicalize() else {
        return ContextFileRead::Missing;
    };
    let Ok(file) = root.join(path).canonicalize() else {
        return ContextFileRead::Missing;
    };
    if !file.starts_with(&root) || !file.is_file() {
        return ContextFileRead::Missing;
    }
    let Ok(bytes) = std::fs::read(&file) else {
        return ContextFileRead::Missing;
    };
    let digest = format!("sha256:{}", sha256_hex(&bytes));
    match String::from_utf8(bytes) {
        Ok(content) if !content.contains('\0') => ContextFileRead::Text { content, digest },
        _ => ContextFileRead::NotText { digest },
    }
}

/// One note as it was loaded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenderedNote {
    pub relative_path: String,
    pub token_count: u64,
}

/// One referenced file as it was loaded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenderedFile {
    pub path: String,
    pub status: ContextFileStatus,
    pub token_count: u64,
}

/// A Context rendered into the one message that loads it, for MCP, Copy, and the CLI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenderedContext {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub text: String,
    /// Approximate tokens of `text`.
    pub token_count: u64,
    pub notes: Vec<RenderedNote>,
    pub files: Vec<RenderedFile>,
}

/// Renders a collection into the one message that loads it.
///
/// The message holds its title and description, then each note in path order, then each
/// referenced file read now from `project_root`. A file that is missing or not text is listed
/// with its status instead of its contents. `notes` are the collection's documents.
#[must_use]
pub fn render_context(
    collection: &ContextCollection,
    notes: &[ContextDocument],
    project_root: Option<&Path>,
) -> RenderedContext {
    let mut text = format!("# Context: {}\n", collection.title);
    if !collection.description.trim().is_empty() {
        let _ = write!(text, "\n{}\n", collection.description.trim_end());
    }
    let mut sorted = notes.iter().collect::<Vec<_>>();
    sorted.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    let rendered_notes = sorted
        .into_iter()
        .map(|note| {
            let _ = write!(
                text,
                "\n## {}\n\n{}\n",
                note.relative_path,
                note.body.trim_end()
            );
            RenderedNote {
                relative_path: note.relative_path.as_str().to_owned(),
                token_count: note.token_count,
            }
        })
        .collect();
    let rendered_files = collection
        .files
        .iter()
        .map(|file| {
            let read = project_root.map_or(ContextFileRead::Missing, |root| {
                read_context_file(root, &file.path)
            });
            let status = read.status(&file.recorded_digest);
            let _ = write!(text, "\n## File: {}\n\n", file.path);
            match &read {
                ContextFileRead::Text { content, .. } => {
                    let fence = code_fence(content);
                    let language = Path::new(file.path.as_str())
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .unwrap_or_default();
                    let _ = write!(
                        text,
                        "{fence}{language}\n{}\n{fence}\n",
                        content.trim_end_matches('\n')
                    );
                }
                ContextFileRead::NotText { .. } => {
                    text.push_str("(Not text, so it was not loaded.)\n");
                }
                ContextFileRead::Missing => {
                    text.push_str("(Missing: this file was not found in the project folder.)\n");
                }
            }
            RenderedFile {
                path: file.path.as_str().to_owned(),
                status,
                token_count: read.token_count(),
            }
        })
        .collect();
    RenderedContext {
        id: collection.id.as_str().to_owned(),
        slug: collection.slug.clone(),
        title: collection.title.clone(),
        token_count: approximate_tokens(&text),
        text,
        notes: rendered_notes,
        files: rendered_files,
    }
}

/// A backtick fence longer than any backtick run in `content`, so the content cannot close it.
fn code_fence(content: &str) -> String {
    let longest = content
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::identifiers::{ContextCollectionId, ContextDocumentId, ContextFileId};
    use domain::prompt_context::ContextFile;

    const AT: &str = "2026-10-07T00:00:00.000Z";

    fn collection(files: Vec<ContextFile>) -> Result<ContextCollection, Box<dyn Error>> {
        Ok(ContextCollection::try_new(
            ContextCollectionId::try_new("context-1")?,
            "Prompts work".into(),
            "prompts-work".into(),
            "How prompts work.".into(),
            None,
            Vec::new(),
            files,
            AT.into(),
            AT.into(),
        )?)
    }

    fn note(path: &str, body: &str) -> Result<ContextDocument, Box<dyn Error>> {
        Ok(ContextDocument::try_new(
            ContextDocumentId::try_new(format!("document-{}", path.replace('.', "-")))?,
            ContextCollectionId::try_new("context-1")?,
            path.into(),
            path.into(),
            String::new(),
            ContentFormat::Markdown,
            body.into(),
            format!("sha256:{}", sha256_hex(body.as_bytes())),
            AT.into(),
            AT.into(),
        )?)
    }

    fn file(path: &str, recorded: &ContextFileRead) -> Result<ContextFile, Box<dyn Error>> {
        Ok(ContextFile::try_new(
            ContextFileId::try_new(format!("file-{}", path.replace(['.', '/'], "-")))?,
            ContextCollectionId::try_new("context-1")?,
            path.into(),
            recorded
                .digest()
                .ok_or("recorded file is missing")?
                .to_owned(),
            recorded.token_count(),
            AT.into(),
        )?)
    }

    #[test]
    fn render_puts_notes_in_path_order_before_files_read_now() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        std::fs::create_dir_all(root.path().join("src"))?;
        std::fs::write(root.path().join("src/lib.rs"), "fn old() {}\n")?;
        let recorded = read_context_file(root.path(), "src/lib.rs");
        let collection = collection(vec![file("src/lib.rs", &recorded)?])?;
        std::fs::write(root.path().join("src/lib.rs"), "fn new() {}\n")?;
        let notes = [note("rules.md", "- Rule")?, note("brief.md", "Brief")?];

        let rendered = render_context(&collection, &notes, Some(root.path()));

        let brief = rendered.text.find("## brief.md").ok_or("brief missing")?;
        let rules = rendered.text.find("## rules.md").ok_or("rules missing")?;
        let source = rendered
            .text
            .find("## File: src/lib.rs")
            .ok_or("file missing")?;
        assert!(
            rendered
                .text
                .starts_with("# Context: Prompts work\n\nHow prompts work.\n")
        );
        assert!(brief < rules && rules < source);
        assert!(rendered.text.contains("```rs\nfn new() {}\n```"));
        assert!(!rendered.text.contains("old"));
        assert_eq!(rendered.files[0].status, ContextFileStatus::Changed);
        assert_eq!(rendered.token_count, approximate_tokens(&rendered.text));
        assert_eq!(
            rendered
                .notes
                .iter()
                .map(|note| note.relative_path.as_str())
                .collect::<Vec<_>>(),
            ["brief.md", "rules.md"]
        );
        Ok(())
    }

    #[test]
    fn render_lists_missing_and_non_text_files_without_contents() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("gone.md"), "soon gone")?;
        std::fs::write(root.path().join("image.png"), [0_u8, 159, 146, 150])?;
        let gone = file("gone.md", &read_context_file(root.path(), "gone.md"))?;
        let image = file("image.png", &read_context_file(root.path(), "image.png"))?;
        std::fs::remove_file(root.path().join("gone.md"))?;

        let rendered = render_context(&collection(vec![gone, image])?, &[], Some(root.path()));

        assert!(rendered.text.contains("## File: gone.md\n\n(Missing"));
        assert!(rendered.text.contains("## File: image.png\n\n(Not text"));
        assert_eq!(
            rendered
                .files
                .iter()
                .map(|file| (file.status, file.token_count))
                .collect::<Vec<_>>(),
            [
                (ContextFileStatus::Missing, 0),
                (ContextFileStatus::NotText, 0)
            ]
        );
        Ok(())
    }

    #[test]
    fn files_without_a_project_folder_read_as_missing() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("a.md"), "a")?;
        let reference = file("a.md", &read_context_file(root.path(), "a.md"))?;
        let rendered = render_context(&collection(vec![reference])?, &[], None);
        assert_eq!(rendered.files[0].status, ContextFileStatus::Missing);
        Ok(())
    }

    #[test]
    fn reads_never_leave_the_project_folder() -> Result<(), Box<dyn Error>> {
        let outer = tempfile::tempdir()?;
        let root = outer.path().join("project");
        std::fs::create_dir_all(&root)?;
        std::fs::write(outer.path().join("secret.txt"), "secret")?;
        assert_eq!(
            read_context_file(&root, "../secret.txt"),
            ContextFileRead::Missing
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outer.path().join("secret.txt"), root.join("link.txt"))?;
            assert_eq!(
                read_context_file(&root, "link.txt"),
                ContextFileRead::Missing
            );
        }
        assert_eq!(read_context_file(&root, "."), ContextFileRead::Missing);
        Ok(())
    }

    #[test]
    fn a_fence_outlasts_backticks_in_the_content() {
        assert_eq!(code_fence("plain"), "```");
        assert_eq!(code_fence("```rust\n```"), "````");
    }

    #[test]
    fn status_compares_the_recorded_digest() {
        let read = ContextFileRead::Text {
            content: "x".into(),
            digest: "sha256:a".into(),
        };
        assert_eq!(read.status("sha256:a"), ContextFileStatus::Current);
        assert_eq!(read.status("sha256:b"), ContextFileStatus::Changed);
    }
}
