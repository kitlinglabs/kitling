//! The SQL metadata index derived from authority: summaries, status counts, and resource rows.

use super::{
    AwaitedDelivery, LibraryAttention, MAX_RESOURCE_PAYLOAD_BYTES, PortablePaths, sqlite_error,
    sqlite_integer, usize_from_i64, usize_from_i64_sql,
};
use crate::{LibraryError, LibraryMetadataSummary, LibraryResourceSummary};
use domain::{
    installation::InstallationStatus,
    library::LibrarySnapshot,
    lineage::{RevisionProvenance, RevisionSource},
    resource::{Resource, ResourceKind},
};
use rusqlite::{Connection, Row, Transaction, params};
use std::collections::HashMap;

pub(super) fn metadata_summary_from_snapshot(snapshot: &LibrarySnapshot) -> LibraryMetadataSummary {
    let resources = snapshot
        .resources
        .iter()
        .map(|resource| LibraryResourceSummary {
            id: resource.id.to_string(),
            name: resource.name.clone(),
            description: resource.description.clone(),
            kind: resource.kind,
            file_count: resource.files.len(),
            source_count: resource.sources.len(),
            tags: resource.tags.clone(),
        })
        .collect::<Vec<_>>();
    let installed_target_count = snapshot
        .installation_receipts
        .iter()
        .filter(|installation| installation.status != InstallationStatus::NotInstalled)
        .count();
    // A native copy that is gone never waits on the person (it is forgotten, or its harness
    // stops being sent the Resource): only Kitling's delivered copies that are not as
    // delivered do.
    let attention_count = snapshot
        .installation_receipts
        .iter()
        .filter(|installation| installation.status != InstallationStatus::InSync)
        .count();
    LibraryMetadataSummary {
        resources,
        installed_target_count,
        attention_count,
    }
}

/// The portable revision state of `resource`. Provenance keeps each source's identity with its
/// logical path made portable against `paths`, so no machine path enters revision identity.
pub(super) fn revision_summary_from_resource(
    resource: &Resource,
    paths: &PortablePaths,
) -> crate::LibraryRevisionSummary {
    crate::LibraryRevisionSummary {
        resource_id: resource.id.to_string(),
        name: resource.name.clone(),
        description: resource.description.clone(),
        kind: resource.kind,
        invocation_policy: resource.invocation_policy,
        instruction: resource.instruction.clone(),
        version: resource.version.clone(),
        author: resource.author.clone(),
        tags: resource.tags.clone(),
        entrypoint_path: resource.entrypoint_path.clone(),
        bundle_digest: resource.bundle_digest.to_string(),
        files: resource.files.clone(),
        provenance: RevisionProvenance {
            origin: resource.origin,
            sources: resource
                .sources
                .iter()
                .map(|source| RevisionSource {
                    source_id: source.id.clone(),
                    harness: source.harness,
                    scope: source.scope,
                    project_id: source.project_id.clone(),
                    logical_path: paths.source_path(
                        &source.logical_path,
                        source.scope,
                        source.project_id.as_deref(),
                    ),
                    format: source.format,
                    adopted_digest: source.adopted_digest.clone(),
                })
                .collect(),
        },
        created_at: resource.updated_at.clone(),
    }
}

/// Every installation not marked `not-installed`, and every one not in sync: the counts the
/// typed snapshot's metadata records, which a publication checks its rows against.
pub(super) fn authority_status_counts(
    connection: &Connection,
) -> Result<(usize, usize), LibraryError> {
    let not_in_sync = connection
        .query_row(
            "SELECT COUNT(*) FROM installations WHERE status != 'in-sync'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|source| sqlite_error("count authoritative attention rows", source))?;
    Ok((
        installed_target_count(connection)?,
        usize_from_i64(not_in_sync, "authoritative attention count")?,
    ))
}

pub(super) fn installed_target_count(connection: &Connection) -> Result<usize, LibraryError> {
    let installed = connection
        .query_row(
            "SELECT COUNT(*) FROM installations WHERE status != 'not-installed'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|source| sqlite_error("count authoritative installations", source))?;
    usize_from_i64(installed, "authoritative installation count")
}

/// The value the parameter of [`needing_attention`] binds for `awaited`: the ids of the Resources
/// it covers as a JSON array, or NULL when it covers every Resource.
pub(super) fn awaited_delivery_value(
    awaited: &AwaitedDelivery,
) -> Result<Option<String>, LibraryError> {
    match awaited {
        AwaitedDelivery::Nothing => Ok(Some("[]".to_owned())),
        AwaitedDelivery::Resources(resource_ids) => serde_json::to_string(&**resource_ids)
            .map(Some)
            .map_err(|source| {
                LibraryError::Invalid(format!("could not encode the awaited delivery: {source}"))
            }),
        AwaitedDelivery::Everything => Ok(None),
    }
}

/// Whether the installation row `installation` is an `Outdated` copy an awaited delivery is about
/// to update; `awaited` names the parameter binding [`awaited_delivery_value`].
fn awaits_delivery(installation: &str, awaited: &str) -> String {
    format!(
        "({installation}.status = 'outdated'
          AND ({awaited} IS NULL
               OR {installation}.resource_id IN (SELECT value FROM json_each({awaited}))))"
    )
}

/// The ids of Resources needing attention: one of their installations is not in sync, and is not
/// an `Outdated` copy an automatic delivery that is queued or running will update. A native copy
/// that is gone settles on its own, so it is not one. The attention names and the Resources
/// "Needs attention" filter both use this one definition; `awaited` names the parameter binding
/// [`awaited_delivery_value`].
pub(super) fn needing_attention(awaited: &str) -> String {
    format!(
        "SELECT installation.resource_id FROM installations AS installation
         WHERE installation.status != 'in-sync' AND NOT {}",
        awaits_delivery("installation", awaited)
    )
}

/// What needs attention among the installations, `awaited`'s `Outdated` copies left out: the
/// records (interrupted changes are not counted here), the names of the first `limit` Resources
/// by name, how many Resources there are, and how many copies `awaited` left out.
pub(super) fn installation_attention(
    connection: &Connection,
    awaited: &AwaitedDelivery,
    limit: usize,
) -> Result<LibraryAttention, LibraryError> {
    let awaited = awaited_delivery_value(awaited)?;
    let (not_in_sync, awaiting) = connection
        .query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM({}), 0)
                 FROM installations AS installation WHERE installation.status != 'in-sync'",
                awaits_delivery("installation", "?1")
            ),
            params![awaited],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .map_err(|source| sqlite_error("count installations needing attention", source))?;
    let resource_count = connection
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM resources WHERE id IN ({})",
                needing_attention("?1")
            ),
            params![awaited],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|source| sqlite_error("count resources needing attention", source))?;
    let mut statement = connection
        .prepare_cached(&format!(
            "SELECT name FROM resources WHERE id IN ({})
             ORDER BY name COLLATE NOCASE ASC, id ASC LIMIT ?2",
            needing_attention("?1")
        ))
        .map_err(|source| sqlite_error("prepare resources needing attention", source))?;
    let names = statement
        .query_map(
            params![awaited, i64::try_from(limit).unwrap_or(i64::MAX)],
            |row| row.get(0),
        )
        .map_err(|source| sqlite_error("query resources needing attention", source))?
        .collect::<Result<Vec<String>, _>>()
        .map_err(|source| sqlite_error("decode a resource needing attention", source))?;
    let awaiting_delivery_count = usize_from_i64(awaiting, "count of copies awaiting delivery")?;
    Ok(LibraryAttention {
        count: usize_from_i64(not_in_sync, "count of installations needing attention")?
            .saturating_sub(awaiting_delivery_count),
        names,
        resource_count: usize_from_i64(resource_count, "count of resources needing attention")?,
        awaiting_delivery_count,
    })
}

pub(super) fn replace_resource_metadata(
    transaction: &Transaction<'_>,
    summaries: &[LibraryResourceSummary],
    resource_payloads: Option<&[Resource]>,
) -> Result<(), LibraryError> {
    let payloads_by_id = resource_payloads.map(|payloads| {
        payloads
            .iter()
            .map(|payload| (payload.id.as_str(), payload))
            .collect::<HashMap<_, _>>()
    });
    // Search and native-source rows follow `resources` through triggers, which skip unchanged
    // values. The statement is cached: preparing it compiles every trigger on `resources`.
    for (display_order, resource) in summaries.iter().enumerate() {
        let tags_json = serde_json::to_string(&resource.tags).map_err(|source| {
            LibraryError::Invalid(format!(
                "could not encode tags for {}: {source}",
                resource.id
            ))
        })?;
        let payload_json = payloads_by_id
            .as_ref()
            .map(|payloads| {
                let payload = payloads.get(resource.id.as_str()).ok_or_else(|| {
                    LibraryError::Invalid(format!(
                        "verified resource payload {} is missing",
                        resource.id
                    ))
                })?;
                let payload_json = serde_json::to_string(payload).map_err(|source| {
                    LibraryError::Invalid(format!(
                        "could not encode durable resource {}: {source}",
                        resource.id
                    ))
                })?;
                if payload_json.len() > MAX_RESOURCE_PAYLOAD_BYTES {
                    return Err(LibraryError::Invalid(format!(
                        "resource {} detail exceeds the {MAX_RESOURCE_PAYLOAD_BYTES}-byte payload limit",
                        resource.id
                    )));
                }
                Ok(payload_json)
            })
            .transpose()?;
        let file_count = sqlite_integer(resource.file_count, "resource file count")?;
        let source_count = sqlite_integer(resource.source_count, "resource source count")?;
        let display_order = sqlite_integer(display_order, "resource display order")?;
        transaction
            .prepare_cached(
                "INSERT INTO resources
                 (id, name, description, kind, tags_json, file_count, source_count, payload_json,
                  display_order)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(id) DO UPDATE SET
                     name = excluded.name,
                     description = excluded.description,
                     kind = excluded.kind,
                     tags_json = excluded.tags_json,
                     file_count = excluded.file_count,
                     source_count = excluded.source_count,
                     payload_json = COALESCE(excluded.payload_json, resources.payload_json),
                     display_order = excluded.display_order",
            )
            .and_then(|mut statement| {
                statement.execute(params![
                    resource.id,
                    resource.name,
                    resource.description,
                    resource.kind.wire_value(),
                    tags_json,
                    file_count,
                    source_count,
                    payload_json,
                    display_order,
                ])
            })
            .map_err(|source| sqlite_error("insert indexed resource", source))?;
    }
    if summaries.is_empty() {
        transaction
            .execute("DELETE FROM resources", [])
            .map_err(|source| sqlite_error("remove stale indexed resources", source))?;
    } else {
        // One JSON array parameter keeps the statement independent of SQLite's bound-variable
        // limit for arbitrarily large libraries.
        let retained_ids = serde_json::to_string(
            &summaries
                .iter()
                .map(|resource| resource.id.as_str())
                .collect::<Vec<_>>(),
        )
        .map_err(|source| {
            LibraryError::Invalid(format!("could not encode retained resource ids: {source}"))
        })?;
        transaction
            .execute(
                "DELETE FROM resources
                 WHERE id NOT IN (SELECT value FROM json_each(?1))",
                params![retained_ids],
            )
            .map_err(|source| sqlite_error("remove stale indexed resources", source))?;
    }
    // Foreign keys remove a deleted Resource's machine-local rows (reviewed scripts, file
    // approvals and declines, delivery choices, source membership) with it; a source left with
    // no members goes too.
    super::upstream_sources::remove_empty_sources(transaction)
}

pub(super) fn upsert_resource_metadata(
    transaction: &Transaction<'_>,
    resource: &LibraryResourceSummary,
    payload: &Resource,
) -> Result<(), LibraryError> {
    let tags_json = serde_json::to_string(&resource.tags).map_err(|source| {
        LibraryError::Invalid(format!(
            "could not encode tags for {}: {source}",
            resource.id
        ))
    })?;
    let mut persisted = payload.clone();
    persisted.clear_entrypoint_content();
    let payload_json = serde_json::to_string(&persisted).map_err(|source| {
        LibraryError::Invalid(format!(
            "could not encode durable resource {}: {source}",
            resource.id
        ))
    })?;
    if payload_json.len() > MAX_RESOURCE_PAYLOAD_BYTES {
        return Err(LibraryError::Invalid(format!(
            "resource {} detail exceeds the {MAX_RESOURCE_PAYLOAD_BYTES}-byte payload limit",
            resource.id
        )));
    }
    let file_count = sqlite_integer(resource.file_count, "resource file count")?;
    let source_count = sqlite_integer(resource.source_count, "resource source count")?;
    transaction
        .prepare_cached(
            "INSERT INTO resources
             (id, name, description, kind, tags_json, file_count, source_count, payload_json,
              display_order)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                     (SELECT COALESCE(MIN(display_order), 0) - 1 FROM resources))
             ON CONFLICT(id) DO UPDATE SET
                 name = excluded.name,
                 description = excluded.description,
                 kind = excluded.kind,
                 tags_json = excluded.tags_json,
                 file_count = excluded.file_count,
                 source_count = excluded.source_count,
                 payload_json = excluded.payload_json",
        )
        .and_then(|mut statement| {
            statement.execute(params![
                resource.id,
                resource.name,
                resource.description,
                resource.kind.wire_value(),
                tags_json,
                file_count,
                source_count,
                payload_json,
            ])
        })
        .map_err(|source| sqlite_error("upsert indexed resource", source))?;
    Ok(())
}

pub(super) fn resource_summary_from_row(row: &Row<'_>) -> rusqlite::Result<LibraryResourceSummary> {
    let tags_json = row.get::<_, String>(4)?;
    let tags = serde_json::from_str(&tags_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let kind_wire = row.get::<_, String>(3)?;
    let kind = ResourceKind::from_wire(&kind_wire).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            3,
            rusqlite::types::Type::Text,
            format!("unsupported resource kind {kind_wire}").into(),
        )
    })?;
    Ok(LibraryResourceSummary {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        kind,
        tags,
        file_count: usize_from_i64_sql(row.get(5)?, 5)?,
        source_count: usize_from_i64_sql(row.get(6)?, 6)?,
    })
}
