//! Context Collection, Context Document, and Context file reference persistence on the library
//! store.

use super::file_approvals::now_ms;
use super::prompt_context::{
    context_digest, decode_content_format, encode_content_format, row_identifier,
};
use super::timestamps::{expected_timestamp_ms, row_timestamp, timestamp_ms};
use super::{
    LibraryError, LibraryStore, MAX_CONTEXT_QUERY_BYTES, OptimisticDelete, OptimisticUpdate,
    sqlite_error, u64_from_i64_sql, usize_from_i64,
};
use chrono::Utc;
use domain::{
    identifiers::{ContextCollectionId, ContextDocumentId, ContextFileId, ProjectId},
    prompt_context::{
        ContentFormat, ContextCollection, ContextCollectionSummary, ContextDocument,
        ContextDocumentSummary, ContextFile,
    },
};
use engine::contexts::{
    ContextFileRead, ProjectChange, RenderedContext, read_context_file, render_context,
};
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use std::path::PathBuf;
use uuid::Uuid;

/// The columns of a collection page entry, after `FROM context_collections AS collection`.
const COLLECTION_SUMMARY_COLUMNS: &str = "collection.id, collection.title, collection.slug,
    collection.description, collection.project_id, collection.created_at_ms,
    collection.updated_at_ms,
    (SELECT COUNT(*) FROM context_documents AS document
     WHERE document.collection_id = collection.id),
    (SELECT COUNT(*) FROM context_files AS file WHERE file.collection_id = collection.id),
    (SELECT COALESCE(SUM(document.token_count), 0) FROM context_documents AS document
     WHERE document.collection_id = collection.id)
    + (SELECT COALESCE(SUM(file.token_count), 0) FROM context_files AS file
       WHERE file.collection_id = collection.id)";

impl LibraryStore {
    /// Lists local Context Collections without hydrating document bodies. A query matches each of
    /// its words against the collection's title, slug, and description and its notes' names,
    /// paths, descriptions, and bodies; collections whose own fields match rank first.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the collection index cannot be queried.
    pub fn context_collection_page(
        &self,
        request: &engine::content::ContentPageRequest,
    ) -> Result<engine::contexts::ContextCollectionPage, LibraryError> {
        if request.query.len() > MAX_CONTEXT_QUERY_BYTES {
            return Err(LibraryError::Invalid(
                "context query exceeds the size limit".into(),
            ));
        }
        let filter = ContextFilter::new(&request.query);
        let (where_clause, mut values) = filter.where_clause();
        let total_count = usize::try_from(
            self.connection
                .query_row(
                    &format!(
                        "SELECT COUNT(*) FROM context_collections AS collection {where_clause}"
                    ),
                    rusqlite::params_from_iter(values.iter()),
                    |row| row.get::<_, i64>(0),
                )
                .map_err(|source| sqlite_error("count context collections", source))?,
        )
        .map_err(|_| LibraryError::Invalid("context collection count is too large".into()))?;
        let effective_limit = request
            .limit
            .clamp(1, engine::content::ContentPageRequest::MAX_LIMIT);
        let limit = i64::try_from(effective_limit)
            .map_err(|_| LibraryError::Invalid("context page limit is too large".into()))?;
        let offset = i64::try_from(request.offset)
            .map_err(|_| LibraryError::Invalid("context page offset is too large".into()))?;
        let mut order = "lower(collection.title), collection.id".to_owned();
        if let Some(matched) = &filter.matched {
            values.push(rusqlite::types::Value::Text(matched.clone()));
            // Contexts whose own fields match every word come before those matched by notes.
            order = format!(
                "collection.rowid IN (SELECT rowid FROM context_collection_search
                                      WHERE context_collection_search MATCH ?{}) DESC, {order}",
                values.len()
            );
        }
        values.push(rusqlite::types::Value::Integer(limit));
        values.push(rusqlite::types::Value::Integer(offset));
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT {COLLECTION_SUMMARY_COLUMNS}
                 FROM context_collections AS collection {where_clause}
                 ORDER BY {order}
                 LIMIT ?{} OFFSET ?{}",
                values.len() - 1,
                values.len()
            ))
            .map_err(|source| sqlite_error("prepare context collection page", source))?;
        let entries = statement
            .query_map(
                rusqlite::params_from_iter(values.iter()),
                collection_summary_parts,
            )
            .map_err(|source| sqlite_error("read context collection page", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| sqlite_error("decode context collection page", source))?
            .into_iter()
            .map(CollectionSummaryParts::into_summary)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(engine::contexts::ContextCollectionPage {
            offset: request.offset,
            limit: effective_limit,
            query: request.query.clone(),
            total_count,
            entries,
        })
    }

    /// Lists bounded Context Document metadata for one collection, by its id or else its slug.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the collection does not exist or the document index cannot
    /// be queried.
    pub fn context_document_page(
        &self,
        request: &engine::contexts::ContextDocumentPageRequest,
    ) -> Result<engine::contexts::ContextDocumentPage, LibraryError> {
        let collection_id = self
            .connection
            .query_row(
                "SELECT id FROM context_collections WHERE id = ?1 OR slug = ?1
                 ORDER BY id = ?1 DESC LIMIT 1",
                params![request.collection_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|source| sqlite_error("find context collection", source))?
            .ok_or_else(|| {
                LibraryError::NotFound(format!(
                    "context collection {} was not found",
                    request.collection_id
                ))
            })?;
        if request.query.len() > MAX_CONTEXT_QUERY_BYTES {
            return Err(LibraryError::Invalid(
                "context query exceeds the size limit".into(),
            ));
        }
        let total_count = usize::try_from(
            self.connection
                .query_row(
                    "SELECT COUNT(*) FROM context_documents AS document
                     WHERE document.collection_id = ?1
                       AND (?2 = '' OR lower(document.name) LIKE '%' || lower(?2) || '%'
                        OR lower(document.relative_path) LIKE '%' || lower(?2) || '%'
                        OR lower(document.description) LIKE '%' || lower(?2) || '%')",
                    params![collection_id, request.query],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(|source| sqlite_error("count context document page", source))?,
        )
        .map_err(|_| LibraryError::Invalid("context document count is too large".into()))?;
        let effective_limit = request
            .limit
            .clamp(1, engine::content::ContentPageRequest::MAX_LIMIT);
        let limit = i64::try_from(effective_limit).map_err(|_| {
            LibraryError::Invalid("context document page limit is too large".into())
        })?;
        let offset = i64::try_from(request.offset).map_err(|_| {
            LibraryError::Invalid("context document page offset is too large".into())
        })?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT document.id, document.collection_id, document.relative_path,
                        document.name, document.description, document.content_format,
                        document.digest, document.token_count, document.updated_at_ms
                 FROM context_documents AS document
                 WHERE document.collection_id = ?1
                   AND (?2 = '' OR lower(document.name) LIKE '%' || lower(?2) || '%'
                    OR lower(document.relative_path) LIKE '%' || lower(?2) || '%'
                    OR lower(document.description) LIKE '%' || lower(?2) || '%')
                 ORDER BY document.relative_path, document.id
                 LIMIT ?3 OFFSET ?4",
            )
            .map_err(|source| sqlite_error("prepare context document page", source))?;
        let rows = statement
            .query_map(
                params![collection_id, request.query, limit, offset],
                Self::context_document_summary_from_row,
            )
            .map_err(|source| sqlite_error("read context document page", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| sqlite_error("decode context document page", source))?;
        Ok(engine::contexts::ContextDocumentPage {
            collection_id,
            offset: request.offset,
            limit: effective_limit,
            query: request.query.clone(),
            total_count,
            entries: rows,
        })
    }

    /// Loads one complete Context Collection, by its id or else its slug, with its document
    /// metadata and file references.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the collection cannot be found, loaded, or validated.
    pub fn read_context_collection(&self, key: &str) -> Result<ContextCollection, LibraryError> {
        let parts = self
            .connection
            .query_row(
                "SELECT id, title, slug, description, project_id, created_at_ms, updated_at_ms
                 FROM context_collections WHERE id = ?1 OR slug = ?1
                 ORDER BY id = ?1 DESC LIMIT 1",
                params![key],
                |row| {
                    Ok(CollectionParts {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        slug: row.get(2)?,
                        description: row.get(3)?,
                        project_id: row.get(4)?,
                        created_at: row_timestamp(row, 5)?,
                        updated_at: row_timestamp(row, 6)?,
                    })
                },
            )
            .optional()
            .map_err(|source| sqlite_error("read context collection", source))?
            .ok_or_else(|| {
                LibraryError::NotFound(format!("context collection {key} was not found"))
            })?;
        self.context_collection_from_parts(parts)
    }

    /// Loads one Context Document body.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the document cannot be loaded or validated.
    pub fn read_context_document(&self, id: &str) -> Result<ContextDocument, LibraryError> {
        ContextDocumentId::try_new(id.to_owned())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        self.connection
            .query_row(
                "SELECT id, collection_id, relative_path, name, description, content_format,
                        body, digest, created_at_ms, updated_at_ms
                 FROM context_documents WHERE id = ?1",
                params![id],
                Self::context_document_from_row,
            )
            .optional()
            .map_err(|source| sqlite_error("read context document", source))?
            .ok_or_else(|| LibraryError::NotFound(format!("context document {id} was not found")))
    }

    /// Renders a collection, by id or slug, into the text that loads it into a session, reading
    /// its file references from its Project folder now.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the collection or one of its notes cannot be read.
    pub fn render_context_collection(&self, key: &str) -> Result<RenderedContext, LibraryError> {
        let collection = self.read_context_collection(key)?;
        let notes = collection
            .documents
            .iter()
            .map(|document| self.read_context_document(document.id.as_str()))
            .collect::<Result<Vec<_>, _>>()?;
        let root = self.context_project_root(collection.project_id.as_ref())?;
        Ok(render_context(&collection, &notes, root.as_deref()))
    }

    /// Creates a Context Collection with a free slug from its title, and returns it.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the collection is invalid, its Project does not exist, or it
    /// cannot be persisted.
    pub fn create_context_collection(
        &mut self,
        title: String,
        description: String,
        project_id: Option<String>,
    ) -> Result<ContextCollection, LibraryError> {
        let id = ContextCollectionId::try_new(format!("context-{}", Uuid::new_v4()))
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let project_id = self.existing_project_id(project_id)?;
        let timestamp = crate::utc_timestamp(Utc::now());
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin context collection create", source))?;
        let slug = free_context_slug(&transaction, &title)?;
        let collection = ContextCollection::try_new(
            id.clone(),
            title,
            slug,
            description,
            project_id,
            Vec::new(),
            Vec::new(),
            timestamp.clone(),
            timestamp,
        )
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        transaction
            .execute(
                "INSERT INTO context_collections
                    (id, title, slug, description, project_id, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    collection.id.as_str(),
                    collection.title,
                    collection.slug,
                    collection.description,
                    collection.project_id.as_ref().map(ProjectId::as_str),
                    timestamp_ms(&collection.created_at, "Context createdAt")?,
                    timestamp_ms(&collection.updated_at, "Context updatedAt")?
                ],
            )
            .map_err(|source| sqlite_error("create context collection", source))?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit context collection create", source))?;
        self.read_context_collection(&id)
    }

    /// Updates a collection's title, description, and Project while its `updated_at` still
    /// matches. The slug is the Context's address, so a rename keeps it.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the collection cannot be read or written.
    pub fn update_context_collection_if(
        &mut self,
        id: &str,
        title: String,
        description: String,
        project: ProjectChange,
        expected_updated_at: &str,
    ) -> Result<OptimisticUpdate<ContextCollection>, LibraryError> {
        let current = self.read_context_collection(id)?;
        let id = current.id.as_str().to_owned();
        let project_id = match project {
            ProjectChange::Keep => current.project_id,
            ProjectChange::Clear => None,
            ProjectChange::Set(project) => self.existing_project_id(Some(project))?,
        };
        let timestamp = crate::utc_timestamp(Utc::now());
        let collection = ContextCollection::try_new(
            current.id.clone(),
            title,
            current.slug,
            description,
            project_id,
            current.documents,
            current.files,
            current.created_at,
            timestamp,
        )
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin context collection update", source))?;
        let changed = transaction
            .execute(
                "UPDATE context_collections
                 SET title = ?1, description = ?2, project_id = ?3, updated_at_ms = ?4
                 WHERE id = ?5 AND updated_at_ms = ?6",
                params![
                    collection.title,
                    collection.description,
                    collection.project_id.as_ref().map(ProjectId::as_str),
                    timestamp_ms(&collection.updated_at, "Context updatedAt")?,
                    id,
                    expected_timestamp_ms(expected_updated_at)
                ],
            )
            .map_err(|source| sqlite_error("update context collection", source))?;
        if changed != 1 {
            drop(transaction);
            return self
                .read_context_collection(&id)
                .map(OptimisticUpdate::Conflict);
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit context collection update", source))?;
        self.read_context_collection(&id)
            .map(OptimisticUpdate::Updated)
    }

    /// Deletes a collection, its documents, and its file references while its `updated_at` still
    /// matches.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the collection is missing or cannot be deleted.
    pub fn delete_context_collection_if(
        &mut self,
        id: &str,
        expected_updated_at: &str,
    ) -> Result<OptimisticDelete<ContextCollection>, LibraryError> {
        let current = self.read_context_collection(id)?;
        let id = current.id.as_str().to_owned();
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin context collection delete", source))?;
        let changed = transaction
            .execute(
                "DELETE FROM context_collections WHERE id = ?1 AND updated_at_ms = ?2",
                params![id, expected_timestamp_ms(expected_updated_at)],
            )
            .map_err(|source| sqlite_error("delete context collection", source))?;
        if changed != 1 {
            return Ok(OptimisticDelete::Conflict(current));
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit context collection delete", source))?;
        Ok(OptimisticDelete::Deleted)
    }

    /// Creates a Context document in `collection_id` named `name`.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the collection is missing or the document cannot be
    /// written.
    pub fn create_context_document_from_name(
        &mut self,
        collection_id: &str,
        name: String,
    ) -> Result<ContextDocument, LibraryError> {
        let collection = self.read_context_collection(collection_id)?;
        // Names without any ASCII alphanumeric keep the readable `document` stem rather than the
        // Resource slug's hashed fallback.
        let slug = domain::resource::slugify(&name);
        let stem = if name
            .chars()
            .any(|character| character.is_ascii_alphanumeric())
        {
            slug.as_str()
        } else {
            "document"
        };
        let paths = collection
            .documents
            .iter()
            .map(|document| document.relative_path.as_str())
            .collect::<std::collections::HashSet<_>>();
        let mut path = format!("{stem}.md");
        let mut suffix = 2;
        while paths.contains(path.as_str()) {
            path = format!("{stem}-{suffix}.md");
            suffix += 1;
        }
        let body = format!("# {name}\n");
        self.create_context_document(
            collection.id.as_str(),
            path,
            name,
            String::new(),
            ContentFormat::Markdown,
            body,
        )
    }

    /// Creates one validated Context Document.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the document is invalid or cannot be persisted atomically.
    pub fn create_context_document(
        &mut self,
        collection_id: &str,
        relative_path: String,
        name: String,
        description: String,
        content_format: ContentFormat,
        body: String,
    ) -> Result<ContextDocument, LibraryError> {
        let collection = self.read_context_collection(collection_id)?;
        if collection
            .documents
            .iter()
            .any(|document| document.relative_path == relative_path)
        {
            return Err(LibraryError::Invalid(format!(
                "A document named {relative_path} already exists in this context. Choose another name."
            )));
        }
        let id = ContextDocumentId::try_new(format!("document-{}", Uuid::new_v4()))
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let timestamp = crate::utc_timestamp(Utc::now());
        let digest = context_digest(&body);
        let document = ContextDocument::try_new(
            id,
            collection.id,
            relative_path,
            name,
            description,
            content_format,
            body,
            digest,
            timestamp.clone(),
            timestamp,
        )
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let format = encode_content_format(document.content_format)?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin context document create", source))?;
        Self::insert_context_document(&transaction, &document, &format)?;
        Self::touch_context_collection(&transaction, &document.collection_id)?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit context document create", source))?;
        Ok(document)
    }

    /// Updates one document, preserving its identity and creation timestamp, only while its
    /// digest and update timestamp still match the caller's expectation.
    #[allow(
        clippy::too_many_arguments,
        reason = "optimistic update: new fields plus the expected digest/timestamp preconditions"
    )]
    /// # Errors
    ///
    /// Returns a storage error when the document cannot be read or written.
    pub fn update_context_document_if(
        &mut self,
        id: &str,
        relative_path: String,
        name: String,
        description: String,
        content_format: ContentFormat,
        body: String,
        expected_digest: &str,
        expected_updated_at: &str,
    ) -> Result<OptimisticUpdate<ContextDocument>, LibraryError> {
        let current = self.read_context_document(id)?;
        let timestamp = crate::utc_timestamp(Utc::now());
        let digest = context_digest(&body);
        let document = ContextDocument::try_new(
            current.id,
            current.collection_id,
            relative_path,
            name,
            description,
            content_format,
            body,
            digest,
            current.created_at,
            timestamp,
        )
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let format = encode_content_format(document.content_format)?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin context document update", source))?;
        let changed = transaction
            .execute(
                "UPDATE context_documents
                 SET relative_path = ?1, name = ?2, description = ?3, content_format = ?4,
                     body = ?5, digest = ?6, token_count = ?7, updated_at_ms = ?8
                 WHERE id = ?9 AND digest = ?10 AND updated_at_ms = ?11",
                params![
                    document.relative_path.as_str(),
                    document.name.as_str(),
                    document.description,
                    format,
                    document.body,
                    document.digest.as_str(),
                    i64_tokens(document.token_count),
                    timestamp_ms(&document.updated_at, "Context note updatedAt")?,
                    document.id.as_str(),
                    expected_digest,
                    expected_timestamp_ms(expected_updated_at)
                ],
            )
            .map_err(|source| sqlite_error("update context document", source))?;
        if changed != 1 {
            drop(transaction);
            return self
                .read_context_document(id)
                .map(OptimisticUpdate::Conflict);
        }
        Self::touch_context_collection(&transaction, &document.collection_id)?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit context document update", source))?;
        self.read_context_document(id)
            .map(OptimisticUpdate::Updated)
    }

    /// Deletes one Context Document while its digest and `updated_at` still match.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the document is missing or cannot be deleted atomically.
    pub fn delete_context_document_if(
        &mut self,
        id: &str,
        expected_digest: &str,
        expected_updated_at: &str,
    ) -> Result<OptimisticDelete<ContextDocument>, LibraryError> {
        let current = self.read_context_document(id)?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin context document delete", source))?;
        let changed = transaction
            .execute(
                "DELETE FROM context_documents
                 WHERE id = ?1 AND digest = ?2 AND updated_at_ms = ?3",
                params![
                    id,
                    expected_digest,
                    expected_timestamp_ms(expected_updated_at)
                ],
            )
            .map_err(|source| sqlite_error("delete context document", source))?;
        if changed != 1 {
            return Ok(OptimisticDelete::Conflict(current));
        }
        Self::touch_context_collection(&transaction, &current.collection_id)?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit context document delete", source))?;
        Ok(OptimisticDelete::Deleted)
    }

    /// Adds a reference to `path` in the collection's Project folder, recording the file's
    /// digest and token count now, and returns the updated collection.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the collection has no Project, the path is not a canonical
    /// relative path, the file does not exist inside the Project folder, or it is already
    /// referenced.
    pub fn add_context_file(
        &mut self,
        collection_id: &str,
        path: String,
    ) -> Result<ContextCollection, LibraryError> {
        let collection = self.read_context_collection(collection_id)?;
        let Some(root) = self.context_project_root(collection.project_id.as_ref())? else {
            return Err(LibraryError::Invalid(
                "Choose a project for this context before adding files.".into(),
            ));
        };
        domain::identifiers::CanonicalRelativePath::try_new(path.clone())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        if collection.files.iter().any(|file| file.path == path) {
            return Err(LibraryError::Invalid(format!(
                "This context already includes {path}."
            )));
        }
        let read = read_context_file(&root, &path);
        let Some(digest) = read.digest() else {
            return Err(LibraryError::NotFound(format!(
                "{path} was not found in the project folder."
            )));
        };
        let file = ContextFile::try_new(
            ContextFileId::try_new(format!("file-{}", Uuid::new_v4()))
                .map_err(|error| LibraryError::Validation(Box::new(error)))?,
            collection.id.clone(),
            path,
            digest.to_owned(),
            read.token_count(),
            crate::utc_timestamp(Utc::now()),
        )
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin context file add", source))?;
        transaction
            .execute(
                "INSERT INTO context_files
                    (id, collection_id, path, recorded_digest, token_count, recorded_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    file.id.as_str(),
                    file.collection_id.as_str(),
                    file.path.as_str(),
                    file.recorded_digest.as_str(),
                    i64_tokens(file.token_count),
                    timestamp_ms(&file.recorded_at, "Context file recordedAt")?
                ],
            )
            .map_err(|source| sqlite_error("add context file", source))?;
        Self::touch_context_collection(&transaction, &collection.id)?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit context file add", source))?;
        self.read_context_collection(collection.id.as_str())
    }

    /// Removes one file reference and returns the updated collection.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the reference does not exist or cannot be removed.
    pub fn remove_context_file(&mut self, id: &str) -> Result<ContextCollection, LibraryError> {
        let collection_id = self.context_file_collection(id)?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin context file remove", source))?;
        transaction
            .execute("DELETE FROM context_files WHERE id = ?1", params![id])
            .map_err(|source| sqlite_error("remove context file", source))?;
        Self::touch_context_collection(&transaction, &collection_id)?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit context file remove", source))?;
        self.read_context_collection(&collection_id)
    }

    /// Records a referenced file's current digest and token count, so it reads as current, and
    /// returns the updated collection.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the reference does not exist or the file is missing.
    pub fn mark_context_file_current(
        &mut self,
        id: &str,
    ) -> Result<ContextCollection, LibraryError> {
        let collection_id = self.context_file_collection(id)?;
        let collection = self.read_context_collection(&collection_id)?;
        let file = collection
            .files
            .iter()
            .find(|file| file.id.as_str() == id)
            .ok_or_else(|| LibraryError::NotFound(format!("context file {id} was not found")))?;
        let read = self
            .context_project_root(collection.project_id.as_ref())?
            .map_or(ContextFileRead::Missing, |root| {
                read_context_file(&root, &file.path)
            });
        let Some(digest) = read.digest() else {
            return Err(LibraryError::NotFound(format!(
                "{} was not found in the project folder.",
                file.path
            )));
        };
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin context file refresh", source))?;
        transaction
            .execute(
                "UPDATE context_files SET recorded_digest = ?1, token_count = ?2, recorded_at_ms = ?3
                 WHERE id = ?4",
                params![digest, i64_tokens(read.token_count()), now_ms(), id],
            )
            .map_err(|source| sqlite_error("refresh context file", source))?;
        Self::touch_context_collection(&transaction, &collection.id)?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit context file refresh", source))?;
        self.read_context_collection(&collection_id)
    }

    fn context_file_collection(&self, id: &str) -> Result<String, LibraryError> {
        self.connection
            .query_row(
                "SELECT collection_id FROM context_files WHERE id = ?1",
                params![id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|source| sqlite_error("find context file", source))?
            .ok_or_else(|| LibraryError::NotFound(format!("context file {id} was not found")))
    }

    /// The folder of the Project a Context belongs to, or `None` without one or when the Project
    /// is no longer registered.
    pub(super) fn context_project_root(
        &self,
        project_id: Option<&ProjectId>,
    ) -> Result<Option<PathBuf>, LibraryError> {
        let Some(project_id) = project_id else {
            return Ok(None);
        };
        Ok(self
            .project(project_id.as_str())?
            .map(|project| PathBuf::from(project.path)))
    }

    /// Resolves the Project a Context is moving to, by its id, name, or folder path, to its id.
    pub(super) fn existing_project_id(
        &self,
        project: Option<String>,
    ) -> Result<Option<ProjectId>, LibraryError> {
        let Some(project) = project else {
            return Ok(None);
        };
        let found = match self.project(&project)? {
            Some(found) => Some(found),
            None => self.projects()?.into_iter().find(|candidate| {
                candidate.name == project
                    || std::path::Path::new(&candidate.path) == std::path::Path::new(&project)
            }),
        };
        let Some(found) = found else {
            return Err(LibraryError::NotFound(format!(
                "No Kitling project is registered as {project}"
            )));
        };
        ProjectId::try_new(found.id)
            .map(Some)
            .map_err(|error| LibraryError::Validation(Box::new(error)))
    }

    fn context_collection_from_parts(
        &self,
        parts: CollectionParts,
    ) -> Result<ContextCollection, LibraryError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT id, collection_id, relative_path, name, description, content_format,
                        digest, token_count, updated_at_ms
                 FROM context_documents WHERE collection_id = ?1
                 ORDER BY relative_path, id",
            )
            .map_err(|source| sqlite_error("prepare context document summaries", source))?;
        let documents = statement
            .query_map(params![parts.id], |row| {
                Self::context_document_summary_from_row(row)
            })
            .map_err(|source| sqlite_error("read context document summaries", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| sqlite_error("decode context document summaries", source))?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT id, collection_id, path, recorded_digest, token_count, recorded_at_ms
                 FROM context_files WHERE collection_id = ?1
                 ORDER BY path, id",
            )
            .map_err(|source| sqlite_error("prepare context files", source))?;
        let files = statement
            .query_map(params![parts.id], |row| {
                ContextFile::try_new(
                    row_identifier(row, 0)?,
                    row_identifier(row, 1)?,
                    row.get(2)?,
                    row.get(3)?,
                    u64_from_i64_sql(row.get(4)?, 4)?,
                    row_timestamp(row, 5)?,
                )
                .map_err(|error| rusqlite::Error::InvalidParameterName(error.to_string()))
            })
            .map_err(|source| sqlite_error("read context files", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| sqlite_error("decode context files", source))?;
        ContextCollection::try_new(
            ContextCollectionId::try_new(parts.id)
                .map_err(|error| LibraryError::Validation(Box::new(error)))?,
            parts.title,
            parts.slug,
            parts.description,
            parts
                .project_id
                .map(ProjectId::try_new)
                .transpose()
                .map_err(|error| LibraryError::Validation(Box::new(error)))?,
            documents,
            files,
            parts.created_at,
            parts.updated_at,
        )
        .map_err(|error| LibraryError::Validation(Box::new(error)))
    }

    fn context_document_summary_from_row(
        row: &Row<'_>,
    ) -> rusqlite::Result<ContextDocumentSummary> {
        let format = decode_content_format(&row.get::<_, String>(5)?)?;
        Ok(ContextDocumentSummary {
            id: row_identifier(row, 0)?,
            collection_id: row_identifier(row, 1)?,
            relative_path: row.get(2)?,
            name: row.get(3)?,
            description: row.get(4)?,
            content_format: format,
            digest: row.get(6)?,
            token_count: u64_from_i64_sql(row.get(7)?, 7)?,
            updated_at: row_timestamp(row, 8)?,
        })
    }

    fn context_document_from_row(row: &Row<'_>) -> rusqlite::Result<ContextDocument> {
        let content_format = decode_content_format(&row.get::<_, String>(5)?)
            .map_err(|error| rusqlite::Error::InvalidParameterName(error.to_string()))?;
        ContextDocument::try_new(
            row_identifier(row, 0)?,
            row_identifier(row, 1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            content_format,
            row.get(6)?,
            row.get(7)?,
            row_timestamp(row, 8)?,
            row_timestamp(row, 9)?,
        )
        .map_err(|error| rusqlite::Error::InvalidParameterName(error.to_string()))
    }

    pub(super) fn insert_context_document(
        transaction: &Transaction<'_>,
        document: &ContextDocument,
        format: &str,
    ) -> Result<(), LibraryError> {
        transaction
            .execute(
                "INSERT INTO context_documents
                    (id, collection_id, relative_path, name, description, content_format, body,
                     digest, token_count, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    document.id.as_str(),
                    document.collection_id.as_str(),
                    document.relative_path.as_str(),
                    document.name.as_str(),
                    document.description,
                    format,
                    document.body,
                    document.digest.as_str(),
                    i64_tokens(document.token_count),
                    timestamp_ms(&document.created_at, "Context note createdAt")?,
                    timestamp_ms(&document.updated_at, "Context note updatedAt")?
                ],
            )
            .map_err(|source| sqlite_error("create context document", source))?;
        Ok(())
    }

    pub(super) fn touch_context_collection(
        transaction: &Transaction<'_>,
        collection_id: &str,
    ) -> Result<(), LibraryError> {
        transaction
            .execute(
                "UPDATE context_collections SET updated_at_ms = ?1 WHERE id = ?2",
                params![now_ms(), collection_id],
            )
            .map_err(|source| sqlite_error("touch context collection", source))?;
        Ok(())
    }
}

/// The slug a new Context takes from its title: the title's slug (`context` when it has none),
/// or that slug with the first free numeric suffix when another Context uses it.
pub(super) fn free_context_slug(
    connection: &Connection,
    title: &str,
) -> Result<String, LibraryError> {
    let slug = domain::resource::slugify(title);
    let base = if title
        .chars()
        .any(|character| character.is_ascii_alphanumeric())
        && !slug.is_empty()
    {
        slug.to_string()
    } else {
        "context".to_owned()
    };
    super::free_slug(&base, |slug| {
        connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM context_collections WHERE slug = ?1)",
                params![slug],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|source| sqlite_error("check Context slug", source))
    })
}

/// One collection row read before its documents and files.
struct CollectionParts {
    id: String,
    title: String,
    slug: String,
    description: String,
    project_id: Option<String>,
    created_at: String,
    updated_at: String,
}

/// One collection page row, before validation.
struct CollectionSummaryParts {
    collection: CollectionParts,
    document_count: i64,
    file_count: i64,
    token_count: u64,
}

impl CollectionSummaryParts {
    fn into_summary(self) -> Result<ContextCollectionSummary, LibraryError> {
        let collection = self.collection;
        ContextCollectionSummary::try_new(
            ContextCollectionId::try_new(collection.id)
                .map_err(|error| LibraryError::Validation(Box::new(error)))?,
            collection.title,
            collection.slug,
            collection.description,
            collection
                .project_id
                .map(ProjectId::try_new)
                .transpose()
                .map_err(|error| LibraryError::Validation(Box::new(error)))?,
            usize_from_i64(self.document_count, "context document count")?,
            usize_from_i64(self.file_count, "context file count")?,
            self.token_count,
            collection.created_at,
            collection.updated_at,
        )
        .map_err(|error| LibraryError::Validation(Box::new(error)))
    }
}

fn collection_summary_parts(row: &Row<'_>) -> rusqlite::Result<CollectionSummaryParts> {
    Ok(CollectionSummaryParts {
        collection: CollectionParts {
            id: row.get(0)?,
            title: row.get(1)?,
            slug: row.get(2)?,
            description: row.get(3)?,
            project_id: row.get(4)?,
            created_at: row_timestamp(row, 5)?,
            updated_at: row_timestamp(row, 6)?,
        },
        document_count: row.get(7)?,
        file_count: row.get(8)?,
        token_count: u64_from_i64_sql(row.get(9)?, 9)?,
    })
}

/// A token count as a `SQLite` integer; counts never approach `i64::MAX`.
pub(super) fn i64_tokens(count: u64) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

/// How a search query filters Contexts. Each word of three or more characters must appear in the
/// collection's fields or in one of its notes, through the trigram indexes; shorter words, which
/// trigrams cannot index, must appear as substrings of the same fields.
struct ContextFilter {
    /// Every long word as a quoted FTS5 string, so query syntax is plain text.
    long_terms: Vec<String>,
    /// All long words together, for ranking collections whose own fields match first.
    matched: Option<String>,
    short_terms: Vec<String>,
}

impl ContextFilter {
    fn new(query: &str) -> Self {
        let (long, short): (Vec<&str>, Vec<&str>) = query
            .split_whitespace()
            .partition(|term| term.chars().count() >= 3);
        let long_terms = long
            .iter()
            .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
            .collect::<Vec<_>>();
        Self {
            matched: (!long_terms.is_empty()).then(|| long_terms.join(" ")),
            long_terms,
            short_terms: short.iter().map(|term| term.to_lowercase()).collect(),
        }
    }

    /// The `WHERE ...` clause, or nothing, and its numbered parameters.
    fn where_clause(&self) -> (String, Vec<rusqlite::types::Value>) {
        let mut conditions = Vec::new();
        let mut values = Vec::new();
        for term in &self.long_terms {
            values.push(rusqlite::types::Value::Text(term.clone()));
            let index = values.len();
            conditions.push(format!(
                "(collection.rowid IN (SELECT rowid FROM context_collection_search
                                       WHERE context_collection_search MATCH ?{index})
                  OR collection.id IN (
                      SELECT document.collection_id FROM context_documents AS document
                      WHERE document.rowid IN (SELECT rowid FROM context_search
                                               WHERE context_search MATCH ?{index})))"
            ));
        }
        for term in &self.short_terms {
            values.push(rusqlite::types::Value::Text(term.clone()));
            let index = values.len();
            conditions.push(format!(
                "(instr(lower(collection.title), ?{index}) > 0
                  OR instr(lower(collection.slug), ?{index}) > 0
                  OR instr(lower(collection.description), ?{index}) > 0
                  OR EXISTS (
                      SELECT 1 FROM context_documents AS document
                      WHERE document.collection_id = collection.id
                        AND (instr(lower(document.name), ?{index}) > 0
                          OR instr(lower(document.relative_path), ?{index}) > 0
                          OR instr(lower(document.description), ?{index}) > 0
                          OR instr(lower(document.body), ?{index}) > 0)))"
            ));
        }
        if conditions.is_empty() {
            (String::new(), values)
        } else {
            (format!("WHERE {}", conditions.join(" AND ")), values)
        }
    }
}
