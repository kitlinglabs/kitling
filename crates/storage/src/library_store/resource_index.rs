//! Resource-list query and row decoding for the local library.
//!
//! The [`super::LibraryStore`] remains the owner of the connection and of the public query
//! boundary. Keeping the page SQL here makes the filtering, pagination, and summary projection
//! easier to inspect without adding another storage abstraction.

use super::{
    AwaitedDelivery, GLOBAL_INSTRUCTION_SQL_RESOURCES, LibraryError, LibraryResourcePage,
    LibraryStore, ProjectLens, ResourcePageRequest, ResourceSort,
    authority_metadata::{awaited_delivery_value, needing_attention},
    fts_query, resource_project_scope_filter, sqlite_error, u64_from_i64_sql, usize_from_i64,
    usize_from_i64_sql,
};
use chrono::Utc;
use domain::{
    harness::HarnessId,
    identifiers::{BundleDigest, ResourceId, ResourceSlug, RevisionId},
    installation::InstallationStatus,
    resource::{ResourceKind, SourceStatus},
};
use engine::insights::activity::{
    ActivityCoverage, ActivityCoverageStatus, ActivityWindow, ResourceInsightSummary,
};
use engine::queries::{ResourceInstructionFilter, ResourceTagFilter};
use engine::read_models::{ListedHead, ResourceListEntry};
use rusqlite::{Connection, Row, ToSql, params};
use serde_json::from_str;
use std::collections::{BTreeSet, HashMap};

pub(super) fn read(
    store: &mut LibraryStore,
    request: &ResourcePageRequest,
    awaited: &AwaitedDelivery,
) -> Result<LibraryResourcePage, LibraryError> {
    let query = ResourcePageQuery::from_request(request, awaited)?;
    query.execute(store)
}

/// Upper bound on distinct filter combinations remembered per read-model generation.
const MAX_CACHED_FILTERS: usize = 64;
/// The real path of a Resource's first native source, present ones first.
const ORIGIN_PATH_SQL: &str = "(SELECT origin.real_path FROM native_sources AS origin
      WHERE origin.resource_id = resource.id
      ORDER BY origin.status = 'missing', origin.real_path
      LIMIT 1)";
/// The harness whose edit to Kitling's copy the current version took in, if it did.
const EDITED_IN_SQL: &str = "CASE WHEN json_extract(listed_revision.origin_json, '$.kind')
          = 'edited-in-harness'
      THEN json_extract(listed_revision.origin_json, '$.harness') END";
/// A harness whose copy of Kitling's was changed and waits for the user, the first by name.
const WAITING_EDIT_SQL: &str =
    "(SELECT MIN(installation.harness) FROM installations AS installation
      WHERE installation.resource_id = resource.id AND installation.status = 'modified')";

/// In-process page state remembered for one read-model generation.
///
/// Totals and kind counts depend only on the filter, so repeated page requests with the same
/// filter reuse them. The name-sorted page also remembers the last key it returned so the next
/// contiguous offset seeks the name index instead of skipping `OFFSET` rows. Everything is
/// discarded as soon as any connection commits a change (`data_version`) or this connection
/// writes (`total_changes`).
#[derive(Debug, Default)]
pub(super) struct PageCache {
    generation: Option<(i64, i64)>,
    counts: HashMap<FilterKey, FilterCounts>,
    name_cursors: HashMap<FilterKey, NameCursor>,
}

impl PageCache {
    fn observe(&mut self, generation: (i64, i64)) {
        if self.generation != Some(generation) {
            self.generation = Some(generation);
            self.counts.clear();
            self.name_cursors.clear();
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct FilterKey {
    search_query: Option<String>,
    kind_wire: Option<&'static str>,
    kind_operator: engine::queries::ResourceFilterOperator,
    harness_wire: Option<&'static str>,
    harness_operator: engine::queries::ResourceFilterOperator,
    exclude_global_instructions: bool,
    /// The Needs attention filter, with the awaited delivery it leaves out: its totals change
    /// with that delivery as well as with the data.
    needs_attention: Option<AwaitedDelivery>,
    only_off: bool,
    tag: Option<ResourceTagFilter>,
    project_id: Option<String>,
    project_lens: ProjectLens,
}

/// Counts that depend only on the filters, cached across pages of one query.
type FilterCounts = (i64, [usize; 4], Vec<(HarnessId, usize)>);

#[derive(Clone, Debug)]
struct NameCursor {
    next_offset: usize,
    name: String,
    id: String,
}

fn read_generation(store: &LibraryStore) -> Result<(i64, i64), LibraryError> {
    store
        .connection
        .prepare_cached("SELECT (SELECT data_version FROM pragma_data_version), total_changes()")
        .and_then(|mut statement| statement.query_row([], |row| Ok((row.get(0)?, row.get(1)?))))
        .map_err(|source| sqlite_error("read library read-model generation", source))
}

/// Storage-specific values derived from the public engine request.
///
/// Keeping this as a value object prevents the SQL layer from growing another positional
/// argument list as local-only lenses are added to [`ResourcePageRequest`].
struct ResourcePageQuery<'a> {
    request: &'a ResourcePageRequest,
    search_query: Option<String>,
    kind_wire: Option<&'static str>,
    harness_wire: Option<&'static str>,
    project_id: Option<&'a str>,
    project_lens: ProjectLens,
    exclude_global_instructions: bool,
    activity_now_ms: i64,
    activity_cutoff: Option<i64>,
    /// The delivery whose `Outdated` copies the Needs attention filter leaves out, and, when that
    /// filter is on, the value binding it (see [`awaited_delivery_value`]).
    awaited: &'a AwaitedDelivery,
    awaited_value: Option<String>,
    /// The tag the Tag filter binds, when it names one (not Untagged).
    tag_value: Option<String>,
}

impl<'a> ResourcePageQuery<'a> {
    fn from_request(
        request: &'a ResourcePageRequest,
        awaited: &'a AwaitedDelivery,
    ) -> Result<Self, LibraryError> {
        let activity_now_ms = Utc::now().timestamp_millis();
        Ok(Self {
            request,
            search_query: fts_query(&request.query),
            kind_wire: request.kind.map(ResourceKind::wire_value),
            harness_wire: request.harness.map(HarnessId::wire_value),
            project_id: request.scope.project_id(),
            project_lens: ProjectLens::of(&request.scope),
            exclude_global_instructions: request.instruction_filter
                == ResourceInstructionFilter::ExcludeGlobal,
            activity_now_ms,
            activity_cutoff: request.activity_window.cutoff_ms(activity_now_ms),
            awaited,
            awaited_value: if request.needs_attention {
                awaited_delivery_value(awaited)?
            } else {
                None
            },
            tag_value: match &request.tag {
                Some(ResourceTagFilter::Tag(tag)) => Some(tag.clone()),
                Some(ResourceTagFilter::Untagged) | None => None,
            },
        })
    }

    fn filter_key(&self) -> FilterKey {
        FilterKey {
            search_query: self.search_query.clone(),
            kind_wire: self.kind_wire,
            kind_operator: self.request.kind_operator,
            harness_wire: self.harness_wire,
            harness_operator: self.request.harness_operator,
            exclude_global_instructions: self.exclude_global_instructions,
            needs_attention: self.request.needs_attention.then(|| self.awaited.clone()),
            only_off: self.request.only_off,
            tag: self.request.tag.clone(),
            project_id: self.project_id.map(str::to_owned),
            project_lens: self.project_lens,
        }
    }

    /// The parameter binding the awaited delivery in a query that binds `bound` others before
    /// it, when the Needs attention filter is on.
    fn attention_parameter(&self, bound: usize) -> Option<String> {
        self.request
            .needs_attention
            .then(|| format!("?{}", bound + 1))
    }

    /// The parameter binding the Tag filter's tag in a query that binds `bound` others and then
    /// the awaited delivery's, when the filter names a tag.
    fn tag_parameter(&self, bound: usize) -> Option<String> {
        self.tag_value
            .as_ref()
            .map(|_| format!("?{}", bound + usize::from(self.request.needs_attention) + 1))
    }

    /// The Tag filter for a query whose tag parameter is `parameter`.
    fn tag_filter<'p>(&self, parameter: Option<&'p str>) -> Option<TagFilterSql<'p>> {
        match self.request.tag {
            Some(ResourceTagFilter::Untagged) => Some(TagFilterSql::Untagged),
            Some(ResourceTagFilter::Tag(_)) => parameter.map(TagFilterSql::Tag),
            None => None,
        }
    }

    fn execute(&self, store: &mut LibraryStore) -> Result<LibraryResourcePage, LibraryError> {
        let _span = tracing::debug_span!(
            "storage.resource_page",
            query_len = self.request.query.len(),
            offset = self.request.offset,
            limit = self.request.limit,
            kind = ?self.request.kind,
            harness = ?self.request.harness,
            project_id = self.project_id,
            activity_window = ?self.request.activity_window,
            sort = ?self.request.sort,
        )
        .entered();
        store.ensure_library_ready()?;

        let limit = self.request.limit.clamp(1, super::MAX_PAGE_SIZE);
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let offset_i64 = i64::try_from(self.request.offset).unwrap_or(i64::MAX);
        let generation = read_generation(store)?;
        store.page_cache.observe(generation);
        let key = self.filter_key();
        let (total_count, kind_counts, harness_counts) =
            if let Some(counts) = store.page_cache.counts.get(&key) {
                counts.clone()
            } else {
                let counts = (
                    self.total_count(store)?,
                    self.kind_counts(store)?,
                    self.harness_counts(store)?,
                );
                if store.page_cache.counts.len() >= MAX_CACHED_FILTERS {
                    store.page_cache.counts.clear();
                }
                store.page_cache.counts.insert(key.clone(), counts.clone());
                counts
            };
        let name_sort = self.request.sort == ResourceSort::Name;
        let seek = if name_sort && !self.ranks_by_relevance() && self.request.offset > 0 {
            store
                .page_cache
                .name_cursors
                .get(&key)
                .filter(|cursor| cursor.next_offset == self.request.offset)
                .cloned()
        } else {
            None
        };
        let entries = match &seek {
            Some(cursor) => self.entries(store, limit_i64, 0, Some(cursor))?,
            None => self.entries(store, limit_i64, offset_i64, None)?,
        };
        if name_sort
            && !self.ranks_by_relevance()
            && let Some(last) = entries.last()
        {
            if store.page_cache.name_cursors.len() >= MAX_CACHED_FILTERS {
                store.page_cache.name_cursors.clear();
            }
            store.page_cache.name_cursors.insert(
                key,
                NameCursor {
                    next_offset: self.request.offset.saturating_add(entries.len()),
                    name: last.name.clone(),
                    id: last.id.to_string(),
                },
            );
        }
        let resource_ids = entries
            .iter()
            .map(|entry| entry.id.to_string())
            .collect::<Vec<_>>();
        let mut availability =
            resource_harness_availability(&store.connection, &resource_ids, self.project_id)?;
        let mut entries = entries;
        for entry in &mut entries {
            entry.available_harnesses = availability.remove(entry.id.as_str()).unwrap_or_default();
        }
        if let Some(harness) = self.request.harness
            && self.request.harness_operator == engine::queries::ResourceFilterOperator::Is
        {
            let statuses = harness_resource_statuses(
                &store.connection,
                &resource_ids,
                harness,
                self.project_id,
            )?;
            for entry in &mut entries {
                if let Some((source_status, installation_status)) = statuses.get(entry.id.as_str())
                {
                    entry.harness_source_status = *source_status;
                    entry.harness_installation_status = *installation_status;
                }
            }
        }

        Ok(LibraryResourcePage {
            total_count: usize_from_i64(total_count, "indexed resource count")?,
            kind_counts,
            harness_counts,
            entries,
        })
    }

    /// How many resources each built-in harness has in the current workspace scope, ignoring
    /// the search, kind, and harness filters: which tools are in use Library-wide, so the
    /// sidebar keeps its tools while searching and rows can mark Resources missing from one.
    fn harness_counts(
        &self,
        store: &LibraryStore,
    ) -> Result<Vec<(HarnessId, usize)>, LibraryError> {
        let sql = format!(
            "SELECT harness.value, COUNT(*)
             FROM json_each(?1) AS harness, resources AS resource
             WHERE {}
             GROUP BY harness.value",
            resource_filters(ResourceFilterSql {
                resource_alias: "resource",
                kind_all_parameter: "1 = 1",
                kind_parameter: "NULL",
                kind_operator: engine::queries::ResourceFilterOperator::Is,
                search_parameter: "NULL",
                harness_parameter: "harness.value",
                harness_operator: engine::queries::ResourceFilterOperator::Is,
                exclude_global_parameter: "?2",
                project_parameter: "?3",
                project_lens: self.project_lens,
                global_instruction_sql: GLOBAL_INSTRUCTION_SQL_RESOURCES,
                needs_attention: None,
                only_off: false,
                tag: None,
            })
        );
        let harnesses = serde_json::to_string(
            &HarnessId::BUILT_IN
                .iter()
                .map(|harness| harness.wire_value())
                .collect::<Vec<_>>(),
        )
        .map_err(|source| LibraryError::Invalid(format!("could not encode harnesses: {source}")))?;
        let mut statement = store
            .connection
            .prepare_cached(&sql)
            .map_err(|source| sqlite_error("prepare indexed harness counts", source))?;
        let rows = statement
            .query_map(
                params![harnesses, self.exclude_global_instructions, self.project_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .map_err(|source| sqlite_error("count indexed harness resources", source))?;
        let mut by_wire = HashMap::new();
        for row in rows {
            let (wire, count) =
                row.map_err(|source| sqlite_error("decode indexed harness count", source))?;
            by_wire.insert(wire, count);
        }
        let mut counts = Vec::new();
        for harness in HarnessId::BUILT_IN {
            let count = by_wire.get(harness.wire_value()).copied().unwrap_or(0);
            if count > 0 {
                counts.push((harness, usize_from_i64(count, "indexed harness count")?));
            }
        }
        Ok(counts)
    }

    fn total_count(&self, store: &LibraryStore) -> Result<i64, LibraryError> {
        let attention_parameter = self.attention_parameter(6);
        let tag_parameter = self.tag_parameter(6);
        let sql = format!(
            "SELECT COUNT(*) FROM resources AS resource WHERE {}",
            resource_filters(ResourceFilterSql {
                resource_alias: "resource",
                kind_all_parameter: "?1 = 1",
                kind_parameter: "?2",
                kind_operator: self.request.kind_operator,
                search_parameter: "?3",
                harness_parameter: "?4",
                harness_operator: self.request.harness_operator,
                exclude_global_parameter: "?5",
                project_parameter: "?6",
                project_lens: self.project_lens,
                global_instruction_sql: GLOBAL_INSTRUCTION_SQL_RESOURCES,
                needs_attention: attention_parameter.as_deref(),
                only_off: self.request.only_off,
                tag: self.tag_filter(tag_parameter.as_deref()),
            })
        );
        let mut statement = store
            .connection
            .prepare_cached(&sql)
            .map_err(|source| sqlite_error("prepare count indexed resource page", source))?;
        let kind_all = self.kind_wire.is_none();
        let mut values: Vec<&dyn ToSql> = vec![
            &kind_all,
            &self.kind_wire,
            &self.search_query,
            &self.harness_wire,
            &self.exclude_global_instructions,
            &self.project_id,
        ];
        if attention_parameter.is_some() {
            values.push(&self.awaited_value);
        }
        if tag_parameter.is_some() {
            values.push(&self.tag_value);
        }
        statement
            .query_row(values.as_slice(), |row| row.get::<_, i64>(0))
            .map_err(|source| sqlite_error("count indexed resource page", source))
    }

    fn kind_counts(&self, store: &LibraryStore) -> Result<[usize; 4], LibraryError> {
        let attention_parameter = self.attention_parameter(4);
        let tag_parameter = self.tag_parameter(4);
        let sql = format!(
            "SELECT resource.kind, COUNT(*) FROM resources AS resource WHERE {} GROUP BY resource.kind",
            resource_filters(ResourceFilterSql {
                resource_alias: "resource",
                kind_all_parameter: "1 = 1",
                kind_parameter: "NULL",
                kind_operator: self.request.kind_operator,
                search_parameter: "?1",
                harness_parameter: "?2",
                harness_operator: self.request.harness_operator,
                exclude_global_parameter: "?3",
                project_parameter: "?4",
                project_lens: self.project_lens,
                global_instruction_sql: GLOBAL_INSTRUCTION_SQL_RESOURCES,
                needs_attention: attention_parameter.as_deref(),
                only_off: self.request.only_off,
                tag: self.tag_filter(tag_parameter.as_deref()),
            })
        );
        let mut statement = store
            .connection
            .prepare_cached(&sql)
            .map_err(|source| sqlite_error("prepare indexed kind counts", source))?;
        let mut values: Vec<&dyn ToSql> = vec![
            &self.search_query,
            &self.harness_wire,
            &self.exclude_global_instructions,
            &self.project_id,
        ];
        if attention_parameter.is_some() {
            values.push(&self.awaited_value);
        }
        if tag_parameter.is_some() {
            values.push(&self.tag_value);
        }
        let counts = statement
            .query_map(values.as_slice(), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|source| sqlite_error("query indexed kind counts", source))?;
        let mut kind_counts = [0; 4];
        for count in counts {
            let (kind, count) =
                count.map_err(|source| sqlite_error("decode indexed kind count", source))?;
            if let Some(index) = resource_kind_index_wire(&kind) {
                kind_counts[index] = usize_from_i64(count, "indexed kind count")?;
            }
        }
        Ok(kind_counts)
    }

    fn entries(
        &self,
        store: &LibraryStore,
        limit_i64: i64,
        offset_i64: i64,
        seek: Option<&NameCursor>,
    ) -> Result<Vec<ResourceListEntry>, LibraryError> {
        let sql = self.entries_sql();
        let mut statement = store
            .connection
            .prepare_cached(&sql)
            .map_err(|source| sqlite_error("prepare indexed resource page", source))?;
        let common: [&dyn ToSql; 11] = [
            &self.activity_cutoff,
            &self.activity_now_ms,
            &Option::<&str>::None,
            &self.kind_wire.is_none(),
            &self.kind_wire,
            &self.search_query,
            &self.harness_wire,
            &self.exclude_global_instructions,
            &limit_i64,
            &offset_i64,
            &self.project_id,
        ];
        let seek_name = seek.map(|cursor| cursor.name.as_str());
        let seek_id = seek.map(|cursor| cursor.id.as_str());
        let mut values = common.to_vec();
        if self.request.sort == ResourceSort::Name {
            values.push(&seek_name);
            values.push(&seek_id);
        }
        let search_text = self.request.query.trim();
        if self.ranks_by_relevance() {
            values.push(&search_text);
        }
        debug_assert_eq!(values.len(), self.entries_parameter_count());
        if self.request.needs_attention {
            values.push(&self.awaited_value);
        }
        if self.tag_value.is_some() {
            values.push(&self.tag_value);
        }
        let rows = statement
            .query_map(values.as_slice(), |row| {
                resource_list_entry_from_row(row, self.request.activity_window)
            })
            .map_err(|source| sqlite_error("query indexed resource page", source))?;
        rows.map(|row| row.map_err(|source| sqlite_error("decode indexed resource page", source)))
            .collect()
    }

    /// How many parameters the page query binds before the awaited delivery's: the eleven every
    /// page binds, the name cursor's two in Name order, and the search text when it ranks by
    /// relevance (`?14`).
    fn entries_parameter_count(&self) -> usize {
        let name_cursor = if self.request.sort == ResourceSort::Name {
            2
        } else {
            0
        };
        11 + name_cursor + usize::from(self.ranks_by_relevance())
    }

    fn entries_sql(&self) -> String {
        let attention_parameter = self.attention_parameter(self.entries_parameter_count());
        let tag_parameter = self.tag_parameter(self.entries_parameter_count());
        let filter = resource_filters(ResourceFilterSql {
            resource_alias: "resource",
            kind_all_parameter: "?4 = 1",
            kind_parameter: "?5",
            kind_operator: self.request.kind_operator,
            search_parameter: "?6",
            harness_parameter: "?7",
            harness_operator: self.request.harness_operator,
            exclude_global_parameter: "?8",
            project_parameter: "?11",
            project_lens: self.project_lens,
            global_instruction_sql: GLOBAL_INSTRUCTION_SQL_RESOURCES,
            needs_attention: attention_parameter.as_deref(),
            only_off: self.request.only_off,
            tag: self.tag_filter(tag_parameter.as_deref()),
        });
        let (filtered, selected, order_by) = self.page_ctes(&filter);
        let selected_join = if self.request.sort == ResourceSort::Name {
            "JOIN selected ON selected.id = resource.id"
        } else {
            "JOIN filtered ON filtered.id = resource.id"
        };
        let activity_join = if self.request.sort == ResourceSort::Name {
            "JOIN selected ON selected.id = event.resource_id"
        } else {
            "JOIN filtered ON filtered.id = event.resource_id"
        };
        let footprint_join = if self.request.sort == ResourceSort::Name {
            "JOIN selected ON selected.id = footprint.resource_id"
        } else {
            "JOIN filtered ON filtered.id = footprint.resource_id"
        };
        let limit_clause = if self.request.sort == ResourceSort::Name {
            ""
        } else {
            "LIMIT ?9 OFFSET ?10"
        };
        format!(
            "WITH {filtered}{selected}, activity AS (
                 SELECT event.resource_id,
                        MIN(event.observed_at_ms) AS first_observed_at_ms,
                        MAX(event.observed_at_ms) AS last_observed_at_ms,
                        COUNT(*) AS load_count,
                        COUNT(event.instruction_tokens) AS token_sample_count,
                        COALESCE(SUM(event.instruction_tokens), 0) AS total_instruction_tokens,
                        SUM(CASE WHEN event.confidence = 'confirmed' THEN 1 ELSE 0 END)
                            AS confirmed_loads,
                        SUM(CASE WHEN event.confidence = 'inferred' THEN 1 ELSE 0 END)
                            AS inferred_loads,
                        GROUP_CONCAT(DISTINCT event.harness) AS observed_harnesses
                 FROM resource_activity_events AS event
                 {activity_join}
                 WHERE (?1 IS NULL OR event.observed_at_ms >= ?1)
                   AND event.observed_at_ms <= ?2
                   AND (?3 IS NULL OR event.harness = ?3)
                 GROUP BY event.resource_id
             ), current_footprint AS (
                 SELECT footprint.resource_id,
                        MAX(footprint.instruction_tokens) AS current_instruction_tokens
                 FROM resource_token_footprints AS footprint
                 {footprint_join}
                 JOIN resource_heads AS head
                   ON head.resource_id = footprint.resource_id
                 JOIN resource_revisions AS revision
                   ON revision.revision_id = head.revision_id
                  AND revision.bundle_digest = footprint.bundle_digest
                 GROUP BY footprint.resource_id
             )
             SELECT resource.id, resource.name, resource.description, resource.kind,
                    resource.tags_json, resource.file_count, resource.source_count,
                    activity.first_observed_at_ms, activity.last_observed_at_ms,
                    activity.load_count, activity.token_sample_count,
                    activity.total_instruction_tokens,
                    activity.confirmed_loads, activity.inferred_loads,
                    activity.observed_harnesses,
                    current_footprint.current_instruction_tokens,
                    listed_head.revision_id, listed_revision.bundle_digest, {ORIGIN_PATH_SQL},
                    EXISTS(SELECT 1 FROM resource_off AS off WHERE off.resource_id = resource.id),
                    {EDITED_IN_SQL}, listed_revision.created_at_ms, {WAITING_EDIT_SQL},
                    COALESCE(json_extract(resource.payload_json, '$.slug'), resource.id)
             FROM resources AS resource
             {selected_join}
             LEFT JOIN activity ON activity.resource_id = resource.id
             LEFT JOIN current_footprint ON current_footprint.resource_id = resource.id
             LEFT JOIN resource_heads AS listed_head ON listed_head.resource_id = resource.id
             LEFT JOIN resource_revisions AS listed_revision
               ON listed_revision.revision_id = listed_head.revision_id
             ORDER BY {order_by}
             {limit_clause}"
        )
    }

    /// The `filtered` and `selected` common table expressions for `filter`, and the page's
    /// order. A Name page selects its rows (after the name cursor) before activity is joined.
    fn page_ctes(&self, filter: &str) -> (String, String, String) {
        let order_by = resource_sort_order(self.request.sort);
        let relevance = self.ranks_by_relevance();
        let filtered = if relevance {
            // The name itself, then names starting with the query, then `bm25` over the
            // indexed fields with the weights Prompt search uses (no slug column here).
            let [name, _, description, tags] = domain::text_relevance::FIELD_WEIGHTS;
            format!(
                "filtered AS (
                     SELECT resource.id,
                            CASE WHEN lower(resource.name) = lower(?14) THEN 0
                                 WHEN substr(lower(resource.name), 1, length(?14)) = lower(?14)
                                 THEN 1
                                 ELSE 2 END AS name_tier,
                            bm25(resource_search, {name:?}, {description:?}, {tags:?}) AS relevance
                     FROM resources AS resource
                     JOIN resource_search ON resource_search.rowid = resource.rowid
                     WHERE resource_search MATCH ?6 AND {filter}
                 )"
            )
        } else {
            format!("filtered AS (SELECT resource.id FROM resources AS resource WHERE {filter})")
        };
        let selected = if self.request.sort == ResourceSort::Name {
            let (columns, order) = if relevance {
                (
                    ", filtered.name_tier, filtered.relevance",
                    "filtered.name_tier ASC, filtered.relevance ASC, ",
                )
            } else {
                ("", "")
            };
            format!(
                ", selected AS (
                     SELECT resource.id{columns}
                     FROM resources AS resource
                     JOIN filtered ON filtered.id = resource.id
                     WHERE ?12 IS NULL
                        OR (resource.name COLLATE NOCASE, resource.id) > (?12, ?13)
                     ORDER BY {order}resource.name COLLATE NOCASE ASC, resource.id ASC
                     LIMIT ?9 OFFSET ?10
                 )"
            )
        } else {
            String::new()
        };
        let order_by = if relevance {
            format!("selected.name_tier ASC, selected.relevance ASC, {order_by}")
        } else {
            order_by.to_owned()
        };
        (filtered, selected, order_by)
    }

    /// A search in Name order lists the closest matches first; the other orders keep theirs.
    fn ranks_by_relevance(&self) -> bool {
        self.search_query.is_some() && self.request.sort == ResourceSort::Name
    }
}

#[derive(Clone, Copy)]
struct ResourceFilterSql<'a> {
    resource_alias: &'a str,
    kind_all_parameter: &'a str,
    kind_parameter: &'a str,
    kind_operator: engine::queries::ResourceFilterOperator,
    search_parameter: &'a str,
    harness_parameter: &'a str,
    harness_operator: engine::queries::ResourceFilterOperator,
    exclude_global_parameter: &'a str,
    project_parameter: &'a str,
    project_lens: ProjectLens,
    global_instruction_sql: &'a str,
    /// Only Resources needing attention ([`needing_attention`]), with the parameter binding the
    /// awaited delivery it leaves out.
    needs_attention: Option<&'a str>,
    /// Only Resources that are off (Turn off).
    only_off: bool,
    /// Only one tag's Resources, or the untagged ones.
    tag: Option<TagFilterSql<'a>>,
}

/// The Tag filter as SQL: the parameter binding the tag, or Untagged.
#[derive(Clone, Copy)]
enum TagFilterSql<'a> {
    Tag(&'a str),
    Untagged,
}

fn resource_filters(filter: ResourceFilterSql<'_>) -> String {
    let ResourceFilterSql {
        resource_alias,
        kind_all_parameter,
        kind_parameter,
        kind_operator,
        search_parameter,
        harness_parameter,
        harness_operator,
        exclude_global_parameter,
        project_parameter,
        project_lens,
        global_instruction_sql,
        needs_attention,
        only_off,
        tag,
    } = filter;
    let global_instruction_sql =
        global_instruction_sql.replace("resources.", &format!("{resource_alias}."));
    let off_filter = if only_off {
        format!("{resource_alias}.id IN (SELECT resource_id FROM resource_off)")
    } else {
        "1 = 1".to_owned()
    };
    let tag_filter = match tag {
        Some(TagFilterSql::Tag(parameter)) => format!(
            "EXISTS (SELECT 1 FROM json_each({resource_alias}.tags_json) AS tag
                     WHERE tag.value = {parameter})"
        ),
        Some(TagFilterSql::Untagged) => {
            format!("json_array_length({resource_alias}.tags_json) = 0")
        }
        None => "1 = 1".to_owned(),
    };
    let kind_comparison = if kind_operator == engine::queries::ResourceFilterOperator::Is {
        "="
    } else {
        "!="
    };
    let harness_negation = if harness_operator == engine::queries::ResourceFilterOperator::Is {
        ""
    } else {
        "NOT"
    };
    let attention_filter = needs_attention.map_or_else(
        || "1 = 1".to_owned(),
        |awaited| format!("{resource_alias}.id IN ({})", needing_attention(awaited)),
    );
    format!(
        "({kind_all_parameter} OR {resource_alias}.kind {kind_comparison} {kind_parameter})
         AND ({search_parameter} IS NULL OR {resource_alias}.rowid IN (
             SELECT rowid FROM resource_search WHERE resource_search MATCH {search_parameter}
         ))
         AND ({harness_parameter} IS NULL OR {harness_negation} (EXISTS (
             SELECT 1 FROM native_sources AS source
             WHERE source.resource_id = {resource_alias}.id
               AND source.harness = {harness_parameter}
               AND source.status != 'missing'
         ) OR EXISTS (
             SELECT 1 FROM installations AS installation
             WHERE installation.resource_id = {resource_alias}.id
               AND installation.harness = {harness_parameter}
               AND installation.status NOT IN ('missing', 'not-installed')
         )))
         AND {project_scope_filter}
         AND {attention_filter}
         AND {off_filter}
         AND {tag_filter}
         AND ({exclude_global_parameter} = 0
              OR {resource_alias}.kind != 'instruction'
              OR NOT {global_instruction_sql})",
        project_scope_filter =
            resource_project_scope_filter(resource_alias, project_parameter, project_lens),
    )
}

const fn resource_sort_order(sort: ResourceSort) -> &'static str {
    match sort {
        ResourceSort::Name => "resource.name COLLATE NOCASE ASC, resource.id ASC",
        ResourceSort::LastObservedNewest => {
            "CASE WHEN activity.last_observed_at_ms IS NULL THEN 1 ELSE 0 END ASC, \
             activity.last_observed_at_ms DESC, resource.name COLLATE NOCASE ASC, resource.id ASC"
        }
        ResourceSort::LastObservedOldest => {
            "CASE WHEN activity.last_observed_at_ms IS NULL THEN 1 ELSE 0 END ASC, \
             activity.last_observed_at_ms ASC, resource.name COLLATE NOCASE ASC, resource.id ASC"
        }
        ResourceSort::LoadsDescending => {
            "CASE WHEN activity.load_count IS NULL THEN 1 ELSE 0 END ASC, \
             activity.load_count DESC, resource.name COLLATE NOCASE ASC, resource.id ASC"
        }
        ResourceSort::LoadsAscending => {
            "CASE WHEN activity.load_count IS NULL THEN 1 ELSE 0 END ASC, \
             activity.load_count ASC, resource.name COLLATE NOCASE ASC, resource.id ASC"
        }
        ResourceSort::AverageTokensDescending => {
            "CASE WHEN activity.token_sample_count IS NULL OR activity.token_sample_count = 0 THEN 1 ELSE 0 END ASC, \
             (activity.total_instruction_tokens / activity.token_sample_count) DESC, resource.name COLLATE NOCASE ASC, resource.id ASC"
        }
        ResourceSort::AverageTokensAscending => {
            "CASE WHEN activity.token_sample_count IS NULL OR activity.token_sample_count = 0 THEN 1 ELSE 0 END ASC, \
             (activity.total_instruction_tokens / activity.token_sample_count) ASC, resource.name COLLATE NOCASE ASC, resource.id ASC"
        }
        ResourceSort::ContextImpactDescending => {
            "CASE WHEN activity.token_sample_count IS NULL OR activity.token_sample_count = 0 THEN 1 ELSE 0 END ASC, \
             activity.total_instruction_tokens DESC, resource.name COLLATE NOCASE ASC, resource.id ASC"
        }
        ResourceSort::CurrentFootprintDescending => {
            "CASE WHEN current_footprint.current_instruction_tokens IS NULL THEN 1 ELSE 0 END ASC, \
             current_footprint.current_instruction_tokens DESC, resource.name COLLATE NOCASE ASC, resource.id ASC"
        }
    }
}

fn resource_kind_index_wire(kind: &str) -> Option<usize> {
    match kind {
        "skill" => Some(0),
        "agent" => Some(1),
        "command" => Some(2),
        "instruction" => Some(3),
        _ => None,
    }
}

/// Maps one page row straight to the engine read model.
///
/// Availability and harness-lens statuses are attached afterwards for the page's ids. The
/// activity coverage status is left at its default: only the backend, which knows the usage
/// observers, can decide it.
#[allow(clippy::too_many_lines)]
fn resource_list_entry_from_row(
    row: &Row<'_>,
    window: ActivityWindow,
) -> rusqlite::Result<ResourceListEntry> {
    let id = ResourceId::try_new(row.get::<_, String>(0)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let tags_json = row.get::<_, String>(4)?;
    let tags = from_str(&tags_json).map_err(|error| {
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
    let first_observed_at_ms = row.get::<_, Option<i64>>(7)?;
    let last_observed_at_ms = row.get::<_, Option<i64>>(8)?;
    let load_count = u64_from_i64_sql(row.get::<_, Option<i64>>(9)?.unwrap_or(0), 9)?;
    let token_sample_count = u64_from_i64_sql(row.get::<_, Option<i64>>(10)?.unwrap_or(0), 10)?;
    let total_context_tokens = u64_from_i64_sql(row.get::<_, Option<i64>>(11)?.unwrap_or(0), 11)?;
    let confirmed_loads = u64_from_i64_sql(row.get::<_, Option<i64>>(12)?.unwrap_or(0), 12)?;
    let inferred_loads = u64_from_i64_sql(row.get::<_, Option<i64>>(13)?.unwrap_or(0), 13)?;
    let observed_harnesses = row
        .get::<_, Option<String>>(14)?
        .map(|value| {
            let mut wires = value.split(',').collect::<Vec<_>>();
            wires.sort_unstable();
            wires
                .into_iter()
                .filter_map(|wire| HarnessId::parse(wire).ok())
                .collect()
        })
        .unwrap_or_default();
    let current_instruction_tokens = row
        .get::<_, Option<i64>>(15)?
        .map(|value| u64_from_i64_sql(value, 15))
        .transpose()?;
    let head = match (
        row.get::<_, Option<String>>(16)?,
        row.get::<_, Option<String>>(17)?,
    ) {
        (Some(revision_id), Some(bundle_digest)) => Some(ListedHead {
            revision_id: RevisionId::try_new(revision_id).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    16,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?,
            bundle_digest: BundleDigest::try_new(bundle_digest).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    17,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?,
        }),
        _ => None,
    };
    let origin_summary = row.get::<_, Option<String>>(18)?.and_then(|path| {
        std::path::Path::new(&path)
            .parent()
            .map(|folder| folder.display().to_string())
            .filter(|folder| !folder.is_empty())
    });
    let harness_at = |index: usize| -> rusqlite::Result<Option<HarnessId>> {
        Ok(row
            .get::<_, Option<String>>(index)?
            .and_then(|wire| HarnessId::parse(&wire).ok()))
    };
    let edited_in = match (harness_at(20)?, row.get::<_, Option<i64>>(21)?) {
        (Some(harness), Some(at_ms)) => Some(engine::read_models::EditedIn { harness, at_ms }),
        _ => None,
    };
    let slug = ResourceSlug::try_new(row.get::<_, String>(23)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(23, rusqlite::types::Type::Text, Box::new(error))
    })?;
    Ok(ResourceListEntry {
        id,
        slug,
        name: row.get(1)?,
        description: row.get(2)?,
        kind,
        file_count: usize_from_i64_sql(row.get(5)?, 5)?,
        source_count: usize_from_i64_sql(row.get(6)?, 6)?,
        tags,
        available_harnesses: Vec::new(),
        plugin_harnesses: Vec::new(),
        harness_source_status: None,
        harness_installation_status: None,
        insights: ResourceInsightSummary {
            window,
            last_observed_at_ms,
            first_observed_at_ms,
            load_count,
            token_sample_count,
            total_context_tokens,
            average_tokens_per_load: (token_sample_count > 0)
                .then(|| total_context_tokens / token_sample_count),
            current_instruction_tokens,
            coverage: ActivityCoverage {
                status: ActivityCoverageStatus::default(),
                observed_harnesses,
                confirmed_loads,
                inferred_loads,
            },
        },
        head,
        off: row.get(19)?,
        origin_summary,
        edited_in,
        waiting_edit: harness_at(22)?,
    })
}

type HarnessResourceStatuses = HashMap<String, (Option<SourceStatus>, Option<InstallationStatus>)>;

fn resource_harness_availability(
    connection: &Connection,
    resource_ids: &[String],
    project_id: Option<&str>,
) -> Result<HashMap<String, Vec<HarnessId>>, LibraryError> {
    if resource_ids.is_empty() {
        return Ok(HashMap::new());
    }
    // The page's ids arrive as one JSON array so the statement text is fixed and cached; each
    // branch of the union joins on an indexed prefix: `(resource_id, harness, status)` for sources,
    // `(resource_id, target_id)` for receipts.
    let mut statement = connection
        .prepare_cached(
            "SELECT source.resource_id, source.harness
             FROM json_each(?1) AS page
             JOIN native_sources AS source
               ON source.resource_id = page.value
             WHERE source.status != 'missing'
               AND (?2 IS NULL
                 OR source.scope = 'user'
                 OR (source.scope = 'project' AND source.project_id = ?2))
             UNION ALL
             SELECT installation.resource_id, installation.harness
             FROM json_each(?1) AS page
             JOIN installations AS installation
               ON installation.resource_id = page.value
             JOIN targets AS target ON target.id = installation.target_id
             WHERE installation.status NOT IN ('missing', 'not-installed')
               AND (?2 IS NULL
                 OR target.scope = 'user'
                 OR (target.scope = 'project' AND target.project_id = ?2))",
        )
        .map_err(|source| sqlite_error("prepare resource harness availability", source))?;
    let rows = statement
        .query_map(
            params![resource_id_list(resource_ids)?, project_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .map_err(|source| sqlite_error("query resource harness availability", source))?;
    let mut present = HashMap::<String, BTreeSet<HarnessId>>::new();
    for row in rows {
        let (Some(resource_id), Some(harness)) =
            row.map_err(|source| sqlite_error("decode resource harness availability", source))?
        else {
            continue;
        };
        present
            .entry(resource_id)
            .or_default()
            .insert(harness_id_from_wire(&harness)?);
    }
    Ok(present
        .into_iter()
        .map(|(resource_id, harnesses)| (resource_id, harnesses.into_iter().collect()))
        .collect())
}

fn resource_id_list(resource_ids: &[String]) -> Result<String, LibraryError> {
    serde_json::to_string(resource_ids).map_err(|source| {
        LibraryError::Invalid(format!("could not encode Resource page ids: {source}"))
    })
}

fn harness_resource_statuses(
    connection: &Connection,
    resource_ids: &[String],
    harness: HarnessId,
    project_id: Option<&str>,
) -> Result<HarnessResourceStatuses, LibraryError> {
    if resource_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let page = resource_id_list(resource_ids)?;
    let harness = harness.wire_value();
    let mut statuses = HarnessResourceStatuses::with_capacity(resource_ids.len());

    // Rows are ordered most-severe first per Resource; the first status seen for each wins.
    let mut source_statement = connection
        .prepare_cached(
            "SELECT source.resource_id, source.status
             FROM json_each(?3) AS page
             JOIN native_sources AS source
               ON source.resource_id = page.value
              AND source.harness = ?1
             WHERE ?2 IS NULL
                OR source.scope = 'user'
                OR (source.scope = 'project' AND source.project_id = ?2)
             ORDER BY source.resource_id, CASE source.status
                 WHEN 'missing' THEN 0
                 ELSE 1
             END",
        )
        .map_err(|source| sqlite_error("prepare harness source statuses", source))?;
    let source_rows = source_statement
        .query_map(params![harness, project_id, page], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|source| sqlite_error("query harness source statuses", source))?;
    for row in source_rows {
        let (resource_id, status) =
            row.map_err(|source| sqlite_error("decode harness source status", source))?;
        if statuses
            .get(&resource_id)
            .is_some_and(|(source, _)| source.is_some())
        {
            continue;
        }
        let status = SourceStatus::from_wire(&status).ok_or_else(|| {
            LibraryError::Invalid(format!("indexed harness source status {status} is invalid"))
        })?;
        statuses.entry(resource_id).or_default().0 = Some(status);
    }

    let mut installation_statement = connection
        .prepare_cached(
            "SELECT installation.resource_id, installation.status
             FROM json_each(?3) AS page
             JOIN installations AS installation
               ON installation.resource_id = page.value
              AND installation.harness = ?1
             JOIN targets AS target ON target.id = installation.target_id
             WHERE ?2 IS NULL
                OR target.scope = 'user'
                OR (target.scope = 'project' AND target.project_id = ?2)
             ORDER BY installation.resource_id, CASE installation.status
                 WHEN 'blocked' THEN 0
                 WHEN 'missing' THEN 1
                 WHEN 'modified' THEN 2
                 WHEN 'outdated' THEN 3
                 WHEN 'in-sync' THEN 4
                 ELSE 5
             END",
        )
        .map_err(|source| sqlite_error("prepare harness installation statuses", source))?;
    let installation_rows = installation_statement
        .query_map(params![harness, project_id, page], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|source| sqlite_error("query harness installation statuses", source))?;
    for row in installation_rows {
        let (resource_id, status) =
            row.map_err(|source| sqlite_error("decode harness installation status", source))?;
        if statuses
            .get(&resource_id)
            .is_some_and(|(_, installation)| installation.is_some())
        {
            continue;
        }
        let status = InstallationStatus::from_wire(&status).ok_or_else(|| {
            LibraryError::Invalid(format!(
                "indexed harness installation status {status} is invalid"
            ))
        })?;
        statuses.entry(resource_id).or_default().1 = Some(status);
    }
    Ok(statuses)
}

fn harness_id_from_wire(harness: &str) -> Result<HarnessId, LibraryError> {
    HarnessId::parse(harness)
        .map_err(|_| LibraryError::Invalid(format!("indexed harness {harness} is invalid")))
}

impl LibraryStore {
    /// Scans only indexed identities in binary ID order, strictly after the cursor.
    ///
    /// # Errors
    ///
    /// Returns an error if the Library metadata or query is invalid.
    pub fn resource_ids_after(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>, LibraryError> {
        self.ensure_library_ready()?;
        let limit = i64::try_from(limit.clamp(1, super::MAX_PAGE_SIZE)).unwrap_or(i64::MAX);
        let (sql, values): (&str, Vec<&dyn ToSql>) = after.as_ref().map_or_else(
            || {
                (
                    "SELECT id FROM resources ORDER BY id LIMIT ?1",
                    vec![&limit as &dyn ToSql],
                )
            },
            |after| {
                (
                    "SELECT id FROM resources WHERE id > ?1 ORDER BY id LIMIT ?2",
                    vec![after, &limit],
                )
            },
        );
        let mut statement = self
            .connection
            .prepare_cached(sql)
            .map_err(|source| sqlite_error("prepare Resource identity scan", source))?;
        statement
            .query_map(values.as_slice(), |row| row.get(0))
            .map_err(|source| sqlite_error("query Resource identity scan", source))?
            .map(|row| row.map_err(|source| sqlite_error("decode Resource identity", source)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::skill_input;
    use crate::{authoring::ResourceAuthoring, library_store::ResourceActivityEvent};
    use tempfile::tempdir;

    #[test]
    fn identity_scan_is_bounded_metadata_only_and_survives_cursor_deletion()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let authoring = ResourceAuthoring::default();
        let mut ids = Vec::new();
        for name in ["Zulu", "Alpha", "Middle", "Last"] {
            let resource = authoring.create_resource(root.path(), skill_input(name, "# Test"))?;
            ids.push(resource.id.clone());
        }
        ids.sort();
        let store = LibraryStore::open(root.path())?;
        std::fs::remove_dir_all(root.path().join("resources"))?;
        store.connection.execute_batch(
            "DROP TABLE resource_activity_events; DROP TABLE resource_token_footprints;",
        )?;
        assert_eq!(store.resource_ids_after(None, 0)?, ids[..1]);
        assert_eq!(store.resource_ids_after(None, 2)?, ids[..2]);
        store
            .connection
            .execute("DELETE FROM resources WHERE id = ?1", [ids[1].as_str()])?;
        assert_eq!(store.resource_ids_after(Some(&ids[1]), 2)?, ids[2..]);
        assert!(store.resource_ids_after(Some(&ids[3]), 2)?.is_empty());
        Ok(())
    }

    #[test]
    fn name_pages_limit_before_activity_enrichment() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let authoring = ResourceAuthoring::default();
        let alpha = authoring.create_resource(root.path(), skill_input("Alpha", "# Alpha"))?;
        let beta = authoring.create_resource(root.path(), skill_input("Beta", "# Beta"))?;
        let mut store = LibraryStore::open(root.path())?;
        store.record_activity_events(
            &[
                ResourceActivityEvent {
                    event_key: "alpha-load".into(),
                    resource_id: alpha.id.to_string(),
                    harness: "codex".into(),
                    source_id: "test".into(),
                    scope: Some("user".into()),
                    observed_at_ms: 10,
                    bundle_digest: Some(alpha.bundle_digest.to_string()),
                    confidence: "confirmed".into(),
                    detection_method: "test".into(),
                    instruction_tokens: Some(12),
                    tokenizer_profile: Some("test".into()),
                    adapter_contract_version: Some(1),
                },
                ResourceActivityEvent {
                    event_key: "beta-load".into(),
                    resource_id: beta.id.to_string(),
                    harness: "codex".into(),
                    source_id: "test".into(),
                    scope: Some("user".into()),
                    observed_at_ms: 11,
                    bundle_digest: Some(beta.bundle_digest.to_string()),
                    confidence: "confirmed".into(),
                    detection_method: "test".into(),
                    instruction_tokens: Some(24),
                    tokenizer_profile: Some("test".into()),
                    adapter_contract_version: Some(1),
                },
            ],
            None,
        )?;

        let first = store.indexed_resource_page(
            &ResourcePageRequest::new(0, 1, "", None),
            &AwaitedDelivery::Nothing,
        )?;
        let second = store.indexed_resource_page(
            &ResourcePageRequest::new(1, 1, "", None),
            &AwaitedDelivery::Nothing,
        )?;
        assert_eq!(first.entries.len(), 1);
        assert_eq!(second.entries.len(), 1);
        assert_eq!(first.entries[0].name, "Alpha");
        assert_eq!(second.entries[0].name, "Beta");
        assert_eq!(first.entries[0].insights.load_count, 1);
        assert_eq!(second.entries[0].insights.load_count, 1);
        Ok(())
    }

    /// A listed row carries its head, so a Delete from the list needs no detail read.
    #[test]
    fn listed_rows_carry_their_head() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let authoring = ResourceAuthoring::default();
        let alpha = authoring.create_resource(root.path(), skill_input("Alpha", "# Alpha"))?;
        let head = crate::test_support::head_revision_id(root.path(), alpha.id.as_str())?;
        let mut store = LibraryStore::open(root.path())?;
        let page = store.indexed_resource_page(
            &ResourcePageRequest::new(0, 10, "", None),
            &AwaitedDelivery::Nothing,
        )?;
        assert_eq!(
            page.entries[0].head,
            Some(ListedHead {
                revision_id: head,
                bundle_digest: alpha.bundle_digest.clone(),
            })
        );
        Ok(())
    }
}
