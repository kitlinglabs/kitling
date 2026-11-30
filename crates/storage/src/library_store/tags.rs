//! The Library's tags (docs/library-control-plan.md, Phase 3), read from each Resource's
//! `tags_json` for the status: each tag with its Resources and what they cost at the start of a
//! session, and how many Resources carry none. Counts cover what the Library lists, so a global
//! instruction (shown above the list, not in it) counts in none of them.

use super::{GLOBAL_INSTRUCTION_SQL_RESOURCES, LibraryError, LibraryStore, sqlite_error};
use domain::{harness::HarnessId, identifiers::ResourceId, resource::ResourceKind};
use engine::read_models::{TagMember, TagSummary};
use std::collections::BTreeMap;

impl LibraryStore {
    /// Every tag a listed Resource carries, by name, and how many listed Resources carry none.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read, or an invalid-data error for a
    /// stored id, kind or harness this build does not know.
    #[allow(clippy::too_many_lines)]
    pub fn tag_summaries(&self) -> Result<(Vec<TagSummary>, usize), LibraryError> {
        let listed =
            format!("(resources.kind != 'instruction' OR NOT {GLOBAL_INSTRUCTION_SQL_RESOURCES})");
        let mut tags = BTreeMap::<String, TagSummary>::new();
        let mut statement = self
            .connection
            .prepare_cached(&format!(
                "SELECT tag.value, COUNT(DISTINCT resources.id)
                 FROM resources, json_each(resources.tags_json) AS tag
                 WHERE {listed}
                 GROUP BY tag.value"
            ))
            .map_err(|source| sqlite_error("prepare tag counts", source))?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|source| sqlite_error("count tags", source))?;
        for row in rows {
            let (name, count) = row.map_err(|source| sqlite_error("decode tag count", source))?;
            tags.insert(
                name.clone(),
                TagSummary {
                    name,
                    resource_count: super::usize_from_i64(count, "tag count")?,
                    switchable: Vec::new(),
                    idle_tokens: None,
                },
            );
        }

        let mut statement = self
            .connection
            .prepare_cached(&format!(
                "SELECT DISTINCT tag.value, resources.id, resources.name, resources.kind,
                        EXISTS(SELECT 1 FROM resource_off AS off
                               WHERE off.resource_id = resources.id)
                 FROM resources, json_each(resources.tags_json) AS tag
                 WHERE resources.kind != 'instruction' AND {listed}
                 ORDER BY tag.value, resources.name COLLATE NOCASE, resources.id"
            ))
            .map_err(|source| sqlite_error("prepare tag members", source))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            })
            .map_err(|source| sqlite_error("read tag members", source))?;
        for row in rows {
            let (tag, id, name, kind, off) =
                row.map_err(|source| sqlite_error("decode tag member", source))?;
            let Some(summary) = tags.get_mut(&tag) else {
                continue;
            };
            summary.switchable.push(TagMember {
                resource_id: ResourceId::try_new(id)
                    .map_err(|error| LibraryError::Validation(Box::new(error)))?,
                name,
                kind: ResourceKind::from_wire(&kind).ok_or_else(|| {
                    LibraryError::Invalid(format!("indexed kind {kind} is invalid"))
                })?,
                off,
            });
        }

        // What each tag's Skills, Agents and Commands that are on add to a session's start in
        // each harness they reach at user scope: the largest listing across that harness's
        // Targets at the head's digest, as Usage counts it.
        let mut statement = self
            .connection
            .prepare_cached(&format!(
                "WITH listing AS (
                     SELECT footprint.resource_id, footprint.harness,
                            MAX(footprint.listing_tokens) AS tokens
                     FROM resource_token_footprints AS footprint
                     JOIN resource_heads AS head ON head.resource_id = footprint.resource_id
                     JOIN resource_revisions AS revision
                       ON revision.revision_id = head.revision_id
                     WHERE revision.bundle_digest = footprint.bundle_digest
                       AND footprint.scope = 'user'
                       AND footprint.listing_tokens IS NOT NULL
                       AND (EXISTS (
                               SELECT 1 FROM native_sources AS source
                               WHERE source.resource_id = footprint.resource_id
                                 AND source.harness = footprint.harness
                                 AND source.scope = 'user'
                                 AND source.status != 'missing')
                            OR EXISTS (
                               SELECT 1 FROM installations AS installation
                               WHERE installation.resource_id = footprint.resource_id
                                 AND installation.harness = footprint.harness
                                 AND installation.scope = 'user'
                                 AND installation.status NOT IN ('missing', 'not-installed')))
                     GROUP BY footprint.resource_id, footprint.harness
                 )
                 SELECT tag.value, listing.harness, SUM(listing.tokens)
                 FROM resources, json_each(resources.tags_json) AS tag
                 JOIN listing ON listing.resource_id = resources.id
                 WHERE resources.kind != 'instruction' AND {listed}
                   AND resources.id NOT IN (SELECT resource_id FROM resource_off)
                 GROUP BY tag.value, listing.harness
                 ORDER BY tag.value, listing.harness"
            ))
            .map_err(|source| sqlite_error("prepare tag listing tokens", source))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|source| sqlite_error("read tag listing tokens", source))?;
        for row in rows {
            let (tag, harness, tokens) =
                row.map_err(|source| sqlite_error("decode tag listing tokens", source))?;
            let Some(summary) = tags.get_mut(&tag) else {
                continue;
            };
            let harness = HarnessId::parse(&harness).map_err(|_| {
                LibraryError::Invalid(format!("indexed harness {harness} is invalid"))
            })?;
            let tokens = u64::try_from(tokens).unwrap_or(0);
            // The largest; the first harness in id order on a tie.
            if summary
                .idle_tokens
                .is_none_or(|(_, largest)| tokens > largest)
            {
                summary.idle_tokens = Some((harness, tokens));
            }
        }

        let untagged = self
            .connection
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM resources
                     WHERE json_array_length(resources.tags_json) = 0 AND {listed}"
                ),
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|source| sqlite_error("count untagged resources", source))?;
        Ok((
            tags.into_values().collect(),
            super::usize_from_i64(untagged, "untagged count")?,
        ))
    }
}
