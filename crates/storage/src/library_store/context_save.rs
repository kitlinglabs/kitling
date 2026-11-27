//! One atomic save to a new or existing Context: its fields, notes, and file references.

use super::context_documents::{free_context_slug, i64_tokens};
use super::prompt_context::{context_digest, encode_content_format};
use super::timestamps::timestamp_ms;
use super::{LibraryError, LibraryStore, OptimisticUpdate, sqlite_error};
use chrono::Utc;
use domain::{
    content_proposal::ContextSave,
    identifiers::{ContextCollectionId, ContextDocumentId, ContextFileId, ProjectId},
    prompt_context::{ContentFormat, ContextCollection, ContextDocument},
};
use engine::contexts::read_context_file;
use rusqlite::params;
use uuid::Uuid;

impl LibraryStore {
    /// Applies `save` in one transaction: creates the Context or updates its fields, writes and
    /// removes notes, and adds, refreshes, and drops file references. An existing Context must
    /// still have `expected_updated_at` when one is given, or nothing changes and the current
    /// Context is returned as the conflict.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the save is malformed, names a missing Context, note, file,
    /// or Project, or cannot be written.
    #[allow(clippy::too_many_lines)] // One transaction; splitting it hides the order of writes.
    pub fn apply_context_save(
        &mut self,
        save: &ContextSave,
        expected_updated_at: Option<&str>,
    ) -> Result<OptimisticUpdate<ContextCollection>, LibraryError> {
        save.validate()
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let existing = save
            .context
            .as_deref()
            .map(|key| self.read_context_collection(key))
            .transpose()?;
        if let (Some(existing), Some(expected)) = (&existing, expected_updated_at)
            && existing.updated_at != expected
        {
            return Ok(OptimisticUpdate::Conflict(existing.clone()));
        }
        let project_id = match &save.project_id {
            Some(project_id) => self.existing_project_id(Some(project_id.clone()))?,
            None => existing
                .as_ref()
                .and_then(|context| context.project_id.clone()),
        };
        for path in &save.remove_notes {
            if !existing.as_ref().is_some_and(|context| {
                context
                    .documents
                    .iter()
                    .any(|document| &document.relative_path == path)
            }) {
                return Err(LibraryError::NotFound(format!("No note at {path}.")));
            }
        }
        for path in &save.remove_files {
            if !existing
                .as_ref()
                .is_some_and(|context| context.files.iter().any(|file| &file.path == path))
            {
                return Err(LibraryError::NotFound(format!(
                    "No file reference to {path}."
                )));
            }
        }
        let root = self.context_project_root(project_id.as_ref())?;
        if !save.files.is_empty() && root.is_none() {
            return Err(LibraryError::Invalid(
                "Choose a project for this context before adding files.".into(),
            ));
        }
        let mut file_reads = Vec::with_capacity(save.files.len());
        for path in &save.files {
            let read = root
                .as_deref()
                .map_or(engine::contexts::ContextFileRead::Missing, |root| {
                    read_context_file(root, path)
                });
            let Some(digest) = read.digest().map(str::to_owned) else {
                return Err(LibraryError::NotFound(format!(
                    "{path} was not found in the project folder."
                )));
            };
            file_reads.push((path, digest, read.token_count()));
        }
        // The note bodies a save replaces, keyed by path, with their ids and creation times.
        let mut current_notes = std::collections::HashMap::new();
        if let Some(context) = &existing {
            for summary in &context.documents {
                if save
                    .notes
                    .iter()
                    .any(|note| note.path == summary.relative_path)
                {
                    let document = self.read_context_document(summary.id.as_str())?;
                    current_notes.insert(summary.relative_path.clone(), document);
                }
            }
        }

        let timestamp = crate::utc_timestamp(Utc::now());
        let stored_now = timestamp_ms(&timestamp, "Context updatedAt")?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin context save", source))?;
        let id = if let Some(context) = &existing {
            let updated = ContextCollection::try_new(
                context.id.clone(),
                save.title.clone().unwrap_or_else(|| context.title.clone()),
                context.slug.clone(),
                save.description
                    .clone()
                    .unwrap_or_else(|| context.description.clone()),
                project_id,
                Vec::new(),
                Vec::new(),
                context.created_at.clone(),
                timestamp.clone(),
            )
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
            let changed = transaction
                .execute(
                    "UPDATE context_collections
                         SET title = ?1, description = ?2, project_id = ?3
                         WHERE id = ?4 AND updated_at_ms = ?5",
                    params![
                        updated.title,
                        updated.description,
                        updated.project_id.as_ref().map(ProjectId::as_str),
                        updated.id.as_str(),
                        timestamp_ms(&context.updated_at, "Context updatedAt")?
                    ],
                )
                .map_err(|source| sqlite_error("update saved context", source))?;
            if changed != 1 {
                drop(transaction);
                return self
                    .read_context_collection(context.id.as_str())
                    .map(OptimisticUpdate::Conflict);
            }
            updated.id
        } else {
            let title = save.title.clone().unwrap_or_default();
            let created = ContextCollection::try_new(
                ContextCollectionId::try_new(format!("context-{}", Uuid::new_v4()))
                    .map_err(|error| LibraryError::Validation(Box::new(error)))?,
                title.clone(),
                free_context_slug(&transaction, &title)?,
                save.description.clone().unwrap_or_default(),
                project_id,
                Vec::new(),
                Vec::new(),
                timestamp.clone(),
                timestamp.clone(),
            )
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
            transaction
                .execute(
                    "INSERT INTO context_collections
                            (id, title, slug, description, project_id, created_at_ms,
                             updated_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![
                        created.id.as_str(),
                        created.title,
                        created.slug,
                        created.description,
                        created.project_id.as_ref().map(ProjectId::as_str),
                        stored_now
                    ],
                )
                .map_err(|source| sqlite_error("create saved context", source))?;
            created.id
        };

        for note in &save.notes {
            let format = ContentFormat::from_path(&note.path);
            let current = current_notes.get(&note.path);
            let name = note.name.clone().unwrap_or_else(|| {
                current.map_or_else(
                    || note_name(&note.path),
                    |document| document.name.to_string(),
                )
            });
            let document = ContextDocument::try_new(
                current
                    .map_or_else(
                        || ContextDocumentId::try_new(format!("document-{}", Uuid::new_v4())),
                        |document| Ok(document.id.clone()),
                    )
                    .map_err(|error| LibraryError::Validation(Box::new(error)))?,
                id.clone(),
                note.path.clone(),
                name,
                current
                    .map(|document| document.description.clone())
                    .unwrap_or_default(),
                format,
                note.body.clone(),
                context_digest(&note.body),
                current.map_or_else(|| timestamp.clone(), |document| document.created_at.clone()),
                timestamp.clone(),
            )
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
            let encoded_format = encode_content_format(document.content_format)?;
            if current.is_some() {
                transaction
                    .execute(
                        "UPDATE context_documents
                         SET name = ?1, content_format = ?2, body = ?3, digest = ?4,
                             token_count = ?5, updated_at_ms = ?6
                         WHERE id = ?7",
                        params![
                            document.name.as_str(),
                            encoded_format,
                            document.body,
                            document.digest.as_str(),
                            i64_tokens(document.token_count),
                            stored_now,
                            document.id.as_str()
                        ],
                    )
                    .map_err(|source| sqlite_error("update saved note", source))?;
            } else {
                Self::insert_context_document(&transaction, &document, &encoded_format)?;
            }
        }
        for path in &save.remove_notes {
            transaction
                .execute(
                    "DELETE FROM context_documents WHERE collection_id = ?1 AND relative_path = ?2",
                    params![id.as_str(), path],
                )
                .map_err(|source| sqlite_error("remove saved note", source))?;
        }
        for (path, digest, tokens) in &file_reads {
            transaction
                .execute(
                    "INSERT INTO context_files
                        (id, collection_id, path, recorded_digest, token_count, recorded_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(collection_id, path) DO UPDATE SET
                        recorded_digest = excluded.recorded_digest,
                        token_count = excluded.token_count,
                        recorded_at_ms = excluded.recorded_at_ms",
                    params![
                        ContextFileId::try_new(format!("file-{}", Uuid::new_v4()))
                            .map_err(|error| LibraryError::Validation(Box::new(error)))?
                            .as_str(),
                        id.as_str(),
                        path,
                        digest,
                        i64_tokens(*tokens),
                        stored_now
                    ],
                )
                .map_err(|source| sqlite_error("save context file", source))?;
        }
        for path in &save.remove_files {
            transaction
                .execute(
                    "DELETE FROM context_files WHERE collection_id = ?1 AND path = ?2",
                    params![id.as_str(), path],
                )
                .map_err(|source| sqlite_error("remove saved context file", source))?;
        }
        Self::touch_context_collection(&transaction, &id)?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit context save", source))?;
        self.read_context_collection(id.as_str())
            .map(OptimisticUpdate::Updated)
    }
}

/// A new note's display name: its file name without the extension.
fn note_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.trim().is_empty())
        .unwrap_or(path)
        .to_owned()
}
