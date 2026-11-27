//! Native `Prompt` and `Context` persistence for one local Library.
//!
//! This module owns the `Prompt`- and `Context`-shaped `SQLite` queries, decoders, digests, and search
//! maintenance while [`super::LibraryStore`] remains the sole owner of the connection.

use super::timestamps::{expected_timestamp_ms, row_timestamp, timestamp_ms};
use super::{
    LibraryError, LibraryStore, MAX_PROMPT_QUERY_BYTES, OptimisticDelete, OptimisticUpdate,
    sqlite_error,
};
use chrono::Utc;
use domain::digest::sha256_hex;
use domain::{
    identifiers::{BundleDigest, PromptId, ResourceName, ResourceSlug},
    inputs::{CreatePromptInput, UpdatePromptInput},
    prompt_context::{ContentFormat, Prompt, PromptSummary},
};
use rusqlite::{Connection, OptionalExtension as _, Row, params};
use uuid::Uuid;

impl LibraryStore {
    /// Lists native Prompts without treating them as Library Resources.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the bounded Prompt index cannot be queried or decoded.
    pub fn prompt_page(
        &self,
        request: &engine::content::ContentPageRequest,
    ) -> Result<engine::prompts::PromptPage, LibraryError> {
        if request.query.len() > MAX_PROMPT_QUERY_BYTES {
            return Err(LibraryError::Invalid(
                "Prompt query exceeds the size limit".into(),
            ));
        }
        let filter = PromptFilter::new(&request.query);
        let (from_where, mut values) = filter.query_clause();
        let total_count = usize::try_from(
            self.connection
                .query_row(
                    &format!("SELECT COUNT(*) {from_where}"),
                    rusqlite::params_from_iter(values.iter()),
                    |row| row.get::<_, i64>(0),
                )
                .map_err(|source| sqlite_error("count native Prompts", source))?,
        )
        .map_err(|_| LibraryError::Invalid("native Prompt count is too large".into()))?;
        let limit = i64::try_from(request.limit)
            .map_err(|_| LibraryError::Invalid("Prompt page limit is too large".into()))?;
        let offset = i64::try_from(request.offset)
            .map_err(|_| LibraryError::Invalid("Prompt page offset is too large".into()))?;
        let order = if filter.matched.is_some() {
            // Name and slug matches outrank description matches, which outrank content matches:
            // the weights `domain::text_relevance` ranks in-memory lists with.
            let [name, slug, description, content] = domain::text_relevance::FIELD_WEIGHTS;
            format!(
                "bm25(prompt_search, {name:?}, {slug:?}, {description:?}, {content:?}), \
                 lower(prompt.name), prompt.id"
            )
        } else {
            "lower(prompt.name), prompt.id".to_owned()
        };
        let limit_index = values.len() + 1;
        values.push(rusqlite::types::Value::Integer(limit));
        values.push(rusqlite::types::Value::Integer(offset));
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT prompt.id, prompt.name, prompt.slug, prompt.description,
                        prompt.content_format, prompt.digest, prompt.updated_at_ms
                 {from_where}
                 ORDER BY {order}
                 LIMIT ?{limit_index} OFFSET ?{}",
                limit_index + 1
            ))
            .map_err(|source| sqlite_error("prepare native Prompt page", source))?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row_timestamp(row, 6)?,
                ))
            })
            .map_err(|source| sqlite_error("read native Prompt page", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| sqlite_error("decode native Prompt page", source))?;
        let entries = rows
            .into_iter()
            .map(
                |(id, name, slug, description, format, digest, updated_at)| {
                    Self::prompt_summary_from_parts(
                        id,
                        name,
                        slug,
                        description,
                        &format,
                        digest,
                        updated_at,
                    )
                },
            )
            .collect::<Result<Vec<_>, _>>()?;
        Ok(engine::prompts::PromptPage {
            offset: request.offset,
            limit: request.limit,
            query: request.query.clone(),
            total_count,
            entries,
        })
    }

    /// Reads one native Prompt by its id, or else by its slug, the address the CLI and MCP use.
    ///
    /// # Errors
    ///
    /// Returns a storage error when no Prompt has that id or slug, or it cannot be read.
    pub fn read_prompt_by_id_or_slug(&self, key: &PromptId) -> Result<Prompt, LibraryError> {
        let id = self
            .connection
            .query_row(
                "SELECT id FROM prompts WHERE id = ?1 OR slug = ?1 ORDER BY id = ?1 DESC LIMIT 1",
                params![key.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|source| sqlite_error("find native Prompt", source))?
            .ok_or_else(|| LibraryError::NotFound(format!("Prompt {key} was not found")))?;
        self.read_prompt(
            &PromptId::try_new(id).map_err(|error| LibraryError::Validation(Box::new(error)))?,
        )
    }

    /// Reads one native Prompt.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Prompt identifier is invalid, missing, or malformed.
    pub(crate) fn read_prompt(&self, id: &PromptId) -> Result<Prompt, LibraryError> {
        let parts = self
            .connection
            .query_row(
                "SELECT id, name, slug, description, content_format, content, digest,
                        created_at_ms, updated_at_ms
                 FROM prompts WHERE id = ?1",
                params![id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row_timestamp(row, 7)?,
                        row_timestamp(row, 8)?,
                    ))
                },
            )
            .optional()
            .map_err(|source| sqlite_error("read native Prompt", source))?
            .ok_or_else(|| LibraryError::NotFound(format!("Prompt {id} was not found")))?;
        Prompt::try_new(
            parts.0,
            parts.1,
            parts.2,
            parts.3,
            decode_content_format(&parts.4)
                .map_err(|error| LibraryError::Validation(Box::new(error)))?,
            parts.5,
            parts.6,
            parts.7,
            parts.8,
        )
        .map_err(|error| LibraryError::Validation(Box::new(error)))
    }

    /// Creates one native Prompt.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the input is invalid or `SQLite` cannot persist the Prompt and
    /// its search row atomically.
    pub fn create_prompt(&mut self, input: CreatePromptInput) -> Result<Prompt, LibraryError> {
        let id = PromptId::try_new(format!("prompt-{}", Uuid::new_v4()))
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let slug = unique_prompt_slug(&self.connection, &input.name)?;
        let timestamp = crate::utc_timestamp(Utc::now());
        let digest = context_digest(&input.content);
        let prompt = Prompt::try_new(
            id.as_str().to_owned(),
            input.name,
            slug,
            input.description,
            input.content_format,
            input.content,
            digest,
            timestamp.clone(),
            timestamp,
        )
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let format = encode_content_format(prompt.content_format)?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin native Prompt create", source))?;
        transaction
            .execute(
                "INSERT INTO prompts
                    (id, name, slug, description, content_format, content, digest, created_at_ms,
                     updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    prompt.id.as_str(),
                    prompt.name.as_str(),
                    prompt.slug.as_str(),
                    prompt.description,
                    format,
                    prompt.content,
                    prompt.digest.as_str(),
                    timestamp_ms(&prompt.created_at, "Prompt createdAt")?,
                    timestamp_ms(&prompt.updated_at, "Prompt updatedAt")?
                ],
            )
            .map_err(|source| sqlite_error("create native Prompt", source))?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit native Prompt create", source))?;
        self.read_prompt(&id)
    }

    /// Updates a Prompt while its digest still matches `expected_digest`.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Prompt cannot be read or written.
    pub fn update_prompt_if(
        &mut self,
        input: UpdatePromptInput,
        expected_digest: &str,
        expected_updated_at: &str,
    ) -> Result<OptimisticUpdate<Prompt>, LibraryError> {
        let current = self.read_prompt(&input.id)?;
        // The slug is the prompt's address, so a rename keeps it.
        let slug = current.slug;
        let timestamp = crate::utc_timestamp(Utc::now());
        let content = input.content;
        let digest = context_digest(&content);
        let prompt = Prompt::try_new(
            input.id.as_str().to_owned(),
            input.name,
            slug.into_string(),
            input.description,
            input.content_format,
            content,
            digest,
            current.created_at,
            timestamp,
        )
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let format = encode_content_format(prompt.content_format)?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin native Prompt update", source))?;
        let changed = transaction
            .execute(
                "UPDATE prompts
                 SET name = ?1, description = ?2, content_format = ?3,
                     content = ?4, digest = ?5, updated_at_ms = ?6
                 WHERE id = ?7 AND digest = ?8 AND updated_at_ms = ?9",
                params![
                    prompt.name.as_str(),
                    prompt.description,
                    format,
                    prompt.content,
                    prompt.digest.as_str(),
                    timestamp_ms(&prompt.updated_at, "Prompt updatedAt")?,
                    prompt.id.as_str(),
                    expected_digest,
                    expected_timestamp_ms(expected_updated_at)
                ],
            )
            .map_err(|source| sqlite_error("update native Prompt", source))?;
        if changed != 1 {
            drop(transaction);
            return self.read_prompt(&input.id).map(OptimisticUpdate::Conflict);
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit native Prompt update", source))?;
        self.read_prompt(&input.id).map(OptimisticUpdate::Updated)
    }

    /// Deletes one native Prompt, by id or slug, and its explicit Resource links while it still
    /// matches the caller's observed digest and timestamp.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Prompt is missing or cannot be deleted atomically.
    pub fn delete_prompt_if(
        &mut self,
        key: &PromptId,
        expected_digest: &str,
        expected_updated_at: &str,
    ) -> Result<OptimisticDelete<Prompt>, LibraryError> {
        let current = self.read_prompt_by_id_or_slug(key)?;
        let id = &current.id;
        if current.digest != expected_digest || current.updated_at != expected_updated_at {
            return Ok(OptimisticDelete::Conflict(current));
        }
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin native Prompt delete", source))?;
        let changed = transaction
            .execute(
                "DELETE FROM prompts WHERE id = ?1 AND digest = ?2 AND updated_at_ms = ?3",
                params![
                    id.as_str(),
                    expected_digest,
                    expected_timestamp_ms(expected_updated_at)
                ],
            )
            .map_err(|source| sqlite_error("delete native Prompt", source))?;
        if changed != 1 {
            drop(transaction);
            return self.read_prompt(id).map(OptimisticDelete::Conflict);
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit native Prompt delete", source))?;
        Ok(OptimisticDelete::Deleted)
    }

    fn prompt_summary_from_parts(
        id: String,
        name: String,
        slug: String,
        description: String,
        format: &str,
        digest: String,
        updated_at: String,
    ) -> Result<PromptSummary, LibraryError> {
        let id =
            PromptId::try_new(id).map_err(|error| LibraryError::Validation(Box::new(error)))?;
        ResourceName::try_new(name.clone())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        ResourceSlug::try_new(slug.clone())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        validate_text_field_for_storage(&description, "description", 4_096)?;
        BundleDigest::try_new(digest.clone())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        validate_timestamp_for_storage(&updated_at, "updatedAt")?;
        Ok(PromptSummary {
            id,
            name,
            slug,
            description,
            content_format: decode_content_format(format)
                .map_err(|error| LibraryError::Validation(Box::new(error)))?,
            digest,
            updated_at,
        })
    }
}

pub(super) fn context_digest(body: &str) -> String {
    format!("sha256:{}", sha256_hex(body))
}

pub(super) fn encode_content_format(format: ContentFormat) -> Result<String, LibraryError> {
    serde_json::to_string(&format)
        .map_err(|error| LibraryError::Invalid(format!("encode content format: {error}")))
}

fn validate_text_field_for_storage(
    value: &str,
    field: &'static str,
    max_bytes: usize,
) -> Result<(), LibraryError> {
    if value.len() > max_bytes || value.contains('\0') {
        return Err(LibraryError::Invalid(format!(
            "native Prompt {field} exceeds the size limit"
        )));
    }
    Ok(())
}

fn validate_timestamp_for_storage(value: &str, field: &'static str) -> Result<(), LibraryError> {
    if value.trim().is_empty() || value.len() > 128 || value.contains('\0') {
        return Err(LibraryError::Invalid(format!(
            "native Prompt {field} is invalid"
        )));
    }
    Ok(())
}

/// Decodes a validated identifier column.
pub(super) fn row_identifier<T>(row: &Row<'_>, index: usize) -> rusqlite::Result<T>
where
    T: TryFrom<String, Error = domain::errors::ValidationError>,
{
    T::try_from(row.get::<_, String>(index)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

/// The slug a new Prompt takes from its name: the name's slug, made free by
/// [`free_prompt_slug`].
fn unique_prompt_slug(connection: &Connection, name: &str) -> Result<String, LibraryError> {
    let base = domain::resource::slugify(name);
    if base.is_empty() {
        return Err(LibraryError::Invalid(
            "native Prompt name must produce a non-empty slug".into(),
        ));
    }
    free_prompt_slug(connection, base.as_str())
}

/// `base`, or `base` with the first free numeric suffix (`review-2`, `review-3`, ...) when another
/// Prompt uses it or Kitling reserves it. A base in the Context prompt namespace (`ctx-...`)
/// first moves out of it to `prompt-ctx-...`, since no suffix would.
pub(super) fn free_prompt_slug(
    connection: &Connection,
    base: &str,
) -> Result<String, LibraryError> {
    let base = if base.starts_with(domain::prompt_context::CONTEXT_PROMPT_PREFIX) {
        format!("prompt-{base}")
    } else {
        base.to_owned()
    };
    super::free_slug(&base, |slug| {
        let present = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM prompts WHERE slug = ?1)",
                params![slug],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|source| sqlite_error("check native Prompt slug", source))?;
        Ok(present || domain::prompt_context::is_reserved_prompt_slug(slug))
    })
}

/// How a search query filters Prompts. Each word of three or more characters must appear
/// somewhere in the Prompt, through the trigram index, which also ranks the matches; shorter
/// words, which trigrams cannot index, must appear as substrings.
struct PromptFilter {
    /// The FTS5 query: every long word as a quoted string, so query syntax is plain text.
    matched: Option<String>,
    short_terms: Vec<String>,
}

impl PromptFilter {
    fn new(query: &str) -> Self {
        let (long, short): (Vec<&str>, Vec<&str>) = query
            .split_whitespace()
            .partition(|term| term.chars().count() >= domain::text_relevance::MIN_INDEXED_CHARS);
        Self {
            matched: (!long.is_empty()).then(|| {
                long.iter()
                    .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
                    .collect::<Vec<_>>()
                    .join(" ")
            }),
            short_terms: short.iter().map(|term| term.to_lowercase()).collect(),
        }
    }

    /// The `FROM ... WHERE ...` clause and its numbered parameters.
    fn query_clause(&self) -> (String, Vec<rusqlite::types::Value>) {
        let mut clause = String::from("FROM prompts AS prompt");
        let mut conditions = Vec::new();
        let mut values = Vec::new();
        if let Some(matched) = &self.matched {
            clause.push_str(" JOIN prompt_search ON prompt_search.rowid = prompt.rowid");
            values.push(rusqlite::types::Value::Text(matched.clone()));
            conditions.push(format!("prompt_search MATCH ?{}", values.len()));
        }
        for term in &self.short_terms {
            values.push(rusqlite::types::Value::Text(term.clone()));
            let index = values.len();
            conditions.push(format!(
                "(instr(lower(prompt.name), ?{index}) > 0
                  OR instr(lower(prompt.slug), ?{index}) > 0
                  OR instr(lower(prompt.description), ?{index}) > 0
                  OR instr(lower(prompt.content), ?{index}) > 0)"
            ));
        }
        if !conditions.is_empty() {
            clause.push_str(" WHERE ");
            clause.push_str(&conditions.join(" AND "));
        }
        (clause, values)
    }
}

pub(super) fn decode_content_format(value: &str) -> rusqlite::Result<ContentFormat> {
    serde_json::from_str(value)
        .map_err(|_| rusqlite::Error::InvalidParameterName("content_format".into()))
}
