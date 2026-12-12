//! Library store tests and the fixtures they share.

use super::authority::empty_library_snapshot;
use super::authority_metadata::replace_resource_metadata;
use super::schema::DATABASE_SCHEMA_VERSION;
use super::*;
use crate::authoring::{LibraryWriteSession, ResourceAuthoring};
use crate::test_support::{skill_input, source_ref};
use chrono::Utc;
use domain::{
    draft::ResourceDraft,
    harness::HarnessId,
    identifiers::{DraftGeneration, DraftId},
    inputs::{CreatePromptInput, CreateResourceInput, UpdatePromptInput, UpdateResourceInput},
    installation::{HarnessTarget, InstallationReceipt, InstallationStatus},
    library::Project,
    prompt_context::{ContentFormat, ContextCollection, ContextDocument},
    resource::{NativeSourceRef, RepresentationFormat, ResourceKind, Scope, SourceStatus},
};
use domain::{
    draft::ResourceDraftWriteOutcome,
    identifiers::{BundleDigest, DeviceId, ResourceId},
    library::{CURRENT_PORTABLE_PACKAGE_VERSION, LibrarySnapshot},
    lineage::{RevisionParents, RevisionProvenance},
    resource::Resource,
};
use rusqlite::params;
use rusqlite::{Connection, ErrorCode, TransactionBehavior};
use std::fs;
use std::path::Path;
use std::time::Duration;
use tempfile::tempdir;

mod activity_insights;
mod authority_tables;
mod context_files;
mod context_prompts;
mod context_saves;
mod draft_generations;
mod eval_runs;
mod installation_history;
mod installations;
mod migrations;
mod native_sources;
mod opening;
mod operation_recovery;
mod portable_history;
mod projects;
mod resource_pages;
mod retention;
mod revision_history;
mod search_paging_and_verification;
mod stored_timestamps;
mod targets;

fn resource_page(
    store: &mut LibraryStore,
    query: &str,
    kind: Option<ResourceKind>,
    offset: usize,
    limit: usize,
) -> Result<LibraryResourcePage, LibraryError> {
    store.indexed_resource_page(&ResourcePageRequest::new(offset, limit, query, kind), None)
}

fn resource_page_for_harness(
    store: &mut LibraryStore,
    query: &str,
    kind: Option<ResourceKind>,
    harness: HarnessId,
    offset: usize,
    limit: usize,
) -> Result<LibraryResourcePage, LibraryError> {
    store.indexed_resource_page(
        &ResourcePageRequest::new(offset, limit, query, kind).for_harness(harness),
        None,
    )
}

fn resource_page_with_insights(
    store: &mut LibraryStore,
    query: &str,
    kind: Option<ResourceKind>,
    offset: usize,
    limit: usize,
    activity_window: ActivityWindow,
    sort: ResourceSort,
) -> Result<LibraryResourcePage, LibraryError> {
    store.indexed_resource_page(
        &ResourcePageRequest::new(offset, limit, query, kind)
            .with_activity_window(activity_window)
            .with_sort(sort),
        None,
    )
}

fn create_test_resource(
    root: &Path,
    input: CreateResourceInput,
) -> Result<Resource, Box<dyn std::error::Error>> {
    Ok(ResourceAuthoring::default().create_resource(root, input)?)
}

fn test_resource_draft(
    resource: &Resource,
    draft_id: &DraftId,
    generation: u64,
    content: &str,
    updated_at: &str,
) -> Result<ResourceDraft, domain::errors::ValidationError> {
    ResourceDraft::try_new(
        draft_id.clone(),
        ResourceId::try_new(resource.id.clone())?,
        None,
        BundleDigest::try_new(resource.bundle_digest.clone())?,
        resource.kind,
        resource.name.clone(),
        resource.description.clone(),
        resource.tags.clone(),
        content.into(),
        DraftGeneration::try_new(generation)?,
        updated_at.into(),
    )
}

fn context_collection_fixture()
-> Result<(tempfile::TempDir, LibraryStore, ContextCollection), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let collection = store.create_context_collection(
        "Engineering standards".into(),
        "Reusable review guidance.".into(),
        None,
    )?;
    Ok((root, store, collection))
}

fn context_document_fixture() -> Result<
    (
        tempfile::TempDir,
        LibraryStore,
        ContextCollection,
        ContextDocument,
    ),
    Box<dyn std::error::Error>,
> {
    let (root, mut store, collection) = context_collection_fixture()?;
    let document = store.create_context_document(
        &collection.id,
        "review.md".into(),
        "Review".into(),
        "Review rules.".into(),
        ContentFormat::Markdown,
        "Original".into(),
    )?;
    Ok((root, store, collection, document))
}

fn reject_context_collection_touches(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(
        "CREATE TEMP TRIGGER reject_context_collection_touch
             BEFORE UPDATE OF updated_at_ms ON context_collections
             BEGIN
                 SELECT RAISE(ABORT, 'forced Context collection touch failure');
             END;",
    )
}

fn indexed_context_bodies(
    connection: &Connection,
    collection_id: &str,
) -> rusqlite::Result<Vec<String>> {
    connection
        .prepare(
            "SELECT search.body FROM context_search AS search
                 JOIN context_documents AS document ON document.rowid = search.rowid
                 WHERE document.collection_id = ?1 ORDER BY document.id",
        )?
        .query_map(params![collection_id], |row| row.get(0))?
        .collect()
}

fn assert_context_touch_failed<T>(result: Result<T, LibraryError>) -> Result<(), LibraryError> {
    match result {
        Err(LibraryError::Sqlite {
            context: "touch context collection",
            ..
        }) => Ok(()),
        Err(error) => Err(LibraryError::Invalid(format!(
            "expected collection touch failure, got {error}"
        ))),
        Ok(_) => Err(LibraryError::Invalid(
            "expected collection touch failure, mutation succeeded".into(),
        )),
    }
}

/// The message SQLite refused a statement with, when a constraint or trigger refused it.
fn constraint_message(error: &rusqlite::Error) -> Option<&str> {
    match error {
        rusqlite::Error::SqliteFailure(failure, Some(message))
            if failure.code == ErrorCode::ConstraintViolation =>
        {
            Some(message)
        }
        _ => None,
    }
}

/// The message of a `LibraryError::Sqlite` from `context` that a constraint refused.
fn refused_in<'error, T>(
    result: &'error Result<T, LibraryError>,
    context: &str,
) -> Option<&'error str> {
    match result {
        Err(LibraryError::Sqlite {
            context: found,
            source,
        }) if *found == context => constraint_message(source),
        _ => None,
    }
}

/// The `ValidationError` a `LibraryError::Validation` carries.
fn validation_error<T>(
    result: &Result<T, LibraryError>,
) -> Option<&domain::errors::ValidationError> {
    match result {
        Err(LibraryError::Validation(error)) => error.downcast_ref(),
        _ => None,
    }
}

fn observer_cursor(
    store: &LibraryStore,
    harness: HarnessId,
    source_id: &str,
) -> Result<Option<engine::usage::UsageCheckpoint>, LibraryError> {
    Ok(store
        .activity_observer_cursors()?
        .into_iter()
        .find(|cursor| {
            cursor.source.harness == harness && cursor.source.source_id.as_str() == source_id
        }))
}

fn activity_event(
    resource_id: &str,
    event_key: &str,
    observed_at_ms: i64,
    instruction_tokens: Option<u64>,
) -> engine::insights::activity::ActivityObservation {
    engine::insights::activity::ActivityObservation {
        event_key: event_key.into(),
        resource_id: ResourceId::try_new(resource_id)
            .unwrap_or_else(|error| panic!("test resource id {resource_id}: {error}")),
        harness: HarnessId::Codex,
        source_id: engine::usage::UsageSourceId::try_new("sessions-jsonl-v1")
            .unwrap_or_else(|error| panic!("test source id: {error}")),
        scope: None,
        observed_at_ms,
        bundle_digest: None,
        confidence: engine::insights::activity::ActivityConfidence::Confirmed,
        detection_method: "test".into(),
        instruction_tokens,
    }
}
