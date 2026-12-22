//! Resource-list query and row decoding for the local library.

use super::SqliteResultExt as _;
use super::{
    GLOBAL_INSTRUCTION_SQL_RESOURCES, LibraryError, LibraryResourcePage, LibraryStore, ProjectLens,
    ResourcePageRequest, ResourceSort, fts_query, resource_project_scope_filter, u64_from_i64_sql,
    usize_from_i64, usize_from_i64_sql,
};
use chrono::Utc;
use domain::{
    harness::HarnessId,
    identifiers::{BundleDigest, ResourceId, ResourceSlug, RevisionId},
    installation::InstallationStatus,
    resource::{ResourceKind, SourceStatus},
};
use engine::harness_catalog::{harness_bit, harnesses_to_mask};
use engine::insights::activity::{
    ActivityCoverage, ActivityCoverageStatus, ActivityWindow, ResourceInsightSummary,
};
use engine::queries::{ResourceInstructionFilter, ResourceOffFilter, ResourceTagFilter};
use engine::read_models::{ListedHead, ResourceListEntry};
use rusqlite::{Connection, Row, ToSql, params};
use serde_json::from_str;
use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;

pub(super) fn read(
    store: &mut LibraryStore,
    request: &ResourcePageRequest,
    active_harnesses: Option<&[HarnessId]>,
) -> Result<LibraryResourcePage, LibraryError> {
    let query = ResourcePageQuery::from_request(request, active_harnesses);
    query.execute(store)
}

const MAX_CACHED_FILTERS: usize = 64;
const ORIGIN_PATH_SQL: &str = "(SELECT origin.real_path FROM native_sources AS origin
      WHERE origin.resource_id = resource.id
      ORDER BY origin.status = 'missing', origin.real_path
      LIMIT 1)";
const EDITED_IN_SQL: &str = "CASE WHEN json_extract(listed_revision.origin_json, '$.kind')
          = 'edited-in-harness'
      THEN json_extract(listed_revision.origin_json, '$.harness') END";

#[derive(Debug, Default)]
pub(super) struct PageCache {
    generation: Option<(i64, i64)>,
    /// On and Off counts per kind; every Off filter shares them, since counts always run as All.
    counts: HashMap<FilterKey, ([usize; 4], [usize; 4])>,
    harness_counts: HashMap<HarnessCountsKey, Vec<(HarnessId, usize)>>,
    tag_counts: HashMap<TagCountsKey, CachedTagCounts>,
    name_cursors: HashMap<(FilterKey, ResourceOffFilter), NameCursor>,
}

impl PageCache {
    fn observe(&mut self, generation: (i64, i64)) {
        if self.generation != Some(generation) {
            self.generation = Some(generation);
            self.counts.clear();
            self.harness_counts.clear();
            self.tag_counts.clear();
            self.name_cursors.clear();
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct HarnessCountsKey {
    exclude_global_instructions: bool,
    project_id: Option<String>,
    project_lens: ProjectLens,
    active_harnesses: Option<ActiveHarnessesKey>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct TagCountsKey {
    search_query: Option<String>,
    kind_wire: Option<&'static str>,
    kind_operator: engine::queries::ResourceFilterOperator,
    harness_wire: Option<&'static str>,
    harness_operator: engine::queries::ResourceFilterOperator,
    exclude_global_instructions: bool,
    source: Option<String>,
    project_id: Option<String>,
    project_lens: ProjectLens,
    active_harnesses: Option<ActiveHarnessesKey>,
}

#[derive(Clone, Debug, Default)]
struct CachedTagCounts {
    tags: Vec<(String, usize, usize)>,
    untagged_on: usize,
    untagged_off: usize,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct FilterKey {
    search_query: Option<String>,
    kind_wire: Option<&'static str>,
    kind_operator: engine::queries::ResourceFilterOperator,
    harness_wire: Option<&'static str>,
    harness_operator: engine::queries::ResourceFilterOperator,
    exclude_global_instructions: bool,
    tag: Option<ResourceTagFilter>,
    source: Option<String>,
    project_id: Option<String>,
    project_lens: ProjectLens,
    active_harnesses: Option<ActiveHarnessesKey>,
}

struct PageCounts {
    total_count: usize,
    on_count: usize,
    off_count: usize,
    kind_counts: [usize; 4],
    harness_counts: Vec<(HarnessId, usize)>,
    tag_counts: Vec<(String, usize)>,
    untagged_count: usize,
}

#[derive(Clone, Debug)]
struct NameCursor {
    next_offset: usize,
    name: String,
    id: String,
}

/// The database's change generation as this connection sees it: another connection's commit
/// moves `data_version`, this one's own writes `total_changes`.
pub(super) fn read_generation(store: &LibraryStore) -> Result<(i64, i64), LibraryError> {
    store
        .connection
        .prepare_cached("SELECT (SELECT data_version FROM pragma_data_version), total_changes()")
        .and_then(|mut statement| statement.query_row([], |row| Ok((row.get(0)?, row.get(1)?))))
        .context("read library read-model generation")
}

/// The active harnesses a cached read was made for: the built-in ones as their canonical mask
/// ([`harnesses_to_mask`]), and the custom ones, which have no bit, sorted.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ActiveHarnessesKey {
    built_in: u16,
    custom: Vec<HarnessId>,
}

impl ActiveHarnessesKey {
    fn of(harnesses: &[HarnessId]) -> Self {
        let mut custom: Vec<HarnessId> = harnesses
            .iter()
            .copied()
            .filter(|harness| harness_bit(*harness).is_none())
            .collect();
        custom.sort_unstable();
        custom.dedup();
        Self {
            built_in: harnesses_to_mask(harnesses.iter().copied()),
            custom,
        }
    }
}

struct ResourcePageQuery<'a> {
    request: &'a ResourcePageRequest,
    active_harnesses: Option<&'a [HarnessId]>,
    active_harnesses_key: Option<ActiveHarnessesKey>,
    harness_inactive: bool,
    search_query: Option<String>,
    /// The search as a name harnesses use. It follows from `search_query`, so no cache key
    /// holds it.
    searched_name: Option<String>,
    kind_wire: Option<&'static str>,
    harness_wire: Option<&'static str>,
    project_id: Option<&'a str>,
    project_lens: ProjectLens,
    exclude_global_instructions: bool,
    activity_now_ms: i64,
    activity_cutoff: Option<i64>,
    tag_value: Option<String>,
    source_value: Option<String>,
}

impl<'a> ResourcePageQuery<'a> {
    fn from_request(
        request: &'a ResourcePageRequest,
        active_harnesses: Option<&'a [HarnessId]>,
    ) -> Self {
        let activity_now_ms = Utc::now().timestamp_millis();
        let harness_inactive = request.harness.is_some_and(|harness| {
            active_harnesses.is_some_and(|active| !active.contains(&harness))
        });
        Self {
            request,
            active_harnesses,
            active_harnesses_key: active_harnesses.map(ActiveHarnessesKey::of),
            harness_inactive,
            search_query: fts_query(&request.query),
            searched_name: engine::plugin_name::searched_name(&request.query),
            kind_wire: request.kind.map(ResourceKind::wire_value),
            harness_wire: request.harness.map(HarnessId::wire_value),
            project_id: request.scope.project_id(),
            project_lens: ProjectLens::of(&request.scope),
            exclude_global_instructions: request.instruction_filter
                == ResourceInstructionFilter::ExcludeGlobal,
            activity_now_ms,
            activity_cutoff: request.activity_window.cutoff_ms(activity_now_ms),
            tag_value: match &request.tag {
                Some(ResourceTagFilter::Tag(tag)) => Some(tag.clone()),
                Some(ResourceTagFilter::Untagged) | None => None,
            },
            source_value: request.source.as_ref().map(ToString::to_string),
        }
    }

    fn filter_key(&self) -> FilterKey {
        FilterKey {
            search_query: self.search_query.clone(),
            kind_wire: self.kind_wire,
            kind_operator: self.request.kind_operator,
            harness_wire: self.harness_wire,
            harness_operator: self.request.harness_operator,
            exclude_global_instructions: self.exclude_global_instructions,
            tag: self.request.tag.clone(),
            source: self.source_value.clone(),
            project_id: self.project_id.map(str::to_owned),
            project_lens: self.project_lens,
            active_harnesses: self.active_harnesses_key.clone(),
        }
    }

    fn tag_parameter(&self, bound: usize) -> Option<String> {
        self.tag_value.as_ref().map(|_| format!("?{}", bound + 1))
    }

    fn source_parameter(&self, bound: usize) -> Option<String> {
        let after = bound + usize::from(self.tag_value.is_some());
        self.source_value
            .as_ref()
            .map(|_| format!("?{}", after + 1))
    }

    fn name_parameter(&self, bound: usize) -> Option<String> {
        let after = bound
            + usize::from(self.tag_value.is_some())
            + usize::from(self.source_value.is_some());
        self.searched_name
            .as_ref()
            .map(|_| format!("?{}", after + 1))
    }

    fn push_filter_values<'v>(&'v self, values: &mut Vec<&'v dyn ToSql>) {
        if self.tag_value.is_some() {
            values.push(&self.tag_value);
        }
        if self.source_value.is_some() {
            values.push(&self.source_value);
        }
        if self.searched_name.is_some() {
            values.push(&self.searched_name);
        }
    }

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
        let PageCounts {
            total_count,
            on_count,
            off_count,
            kind_counts,
            harness_counts,
            tag_counts,
            untagged_count,
        } = self.cached_counts(store, &key)?;
        let name_sort = self.request.sort == ResourceSort::Name;
        let seeks_by_name = name_sort && !self.ranks_by_relevance();
        let cursor_key = (key, self.request.off_filter);
        let seek = if seeks_by_name && self.request.offset > 0 {
            store
                .page_cache
                .name_cursors
                .get(&cursor_key)
                .filter(|cursor| cursor.next_offset == self.request.offset)
                .cloned()
        } else {
            None
        };
        let entries = match &seek {
            Some(cursor) => self.entries(store, limit_i64, 0, Some(cursor))?,
            None => self.entries(store, limit_i64, offset_i64, None)?,
        };
        if seeks_by_name && let Some(last) = entries.last() {
            if store.page_cache.name_cursors.len() >= MAX_CACHED_FILTERS {
                store.page_cache.name_cursors.clear();
            }
            store.page_cache.name_cursors.insert(
                cursor_key,
                NameCursor {
                    next_offset: self.request.offset.saturating_add(entries.len()),
                    name: last.name.clone(),
                    id: last.id.to_string(),
                },
            );
        }
        let resource_ids_json = resource_id_list(&entries)?;
        let (mut availability, mut loaded) = resource_harness_availability(
            &store.connection,
            entries.len(),
            &resource_ids_json,
            self.project_id,
            self.active_harnesses,
        )?;
        let mut entries = entries;
        for entry in &mut entries {
            entry.available_harnesses = availability.remove(entry.id.as_str()).unwrap_or_default();
            entry.loaded_paths = loaded.remove(entry.id.as_str()).unwrap_or_default();
        }
        if let Some(harness) = self.request.harness
            && self.request.harness_operator == engine::queries::ResourceFilterOperator::Is
        {
            let statuses = harness_resource_statuses(
                &store.connection,
                entries.len(),
                &resource_ids_json,
                harness,
                self.project_id,
                self.active_harnesses,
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
            total_count,
            on_count,
            off_count,
            kind_counts,
            harness_counts,
            tag_counts,
            untagged_count,
            entries,
        })
    }

    fn harness_counts(
        &self,
        store: &LibraryStore,
    ) -> Result<Vec<(HarnessId, usize)>, LibraryError> {
        if self.active_harnesses.is_some_and(<[HarnessId]>::is_empty) {
            return Ok(Vec::new());
        }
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
                name_parameter: None,
                harness_parameter: "harness.value",
                harness_operator: engine::queries::ResourceFilterOperator::Is,
                harness_inactive: false,
                exclude_global_parameter: "?2",
                project_parameter: "?3",
                project_lens: self.project_lens,
                global_instruction_sql: GLOBAL_INSTRUCTION_SQL_RESOURCES,
                off_filter: ResourceOffFilter::All,
                tag: None,
                source: None,
            })
        );
        let scoped_harnesses =
            super::authority_metadata::active_harnesses_json(self.active_harnesses)?;
        let harnesses = match scoped_harnesses.as_deref() {
            Some(json) => json,
            None => built_in_harnesses_json()?,
        };
        let mut by_wire = HashMap::new();
        for (wire, count) in super::query_vec(
            &store.connection,
            &sql,
            params![harnesses, self.exclude_global_instructions, self.project_id],
            "count indexed harness resources",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )? {
            by_wire.insert(wire, count);
        }
        let mut counts = Vec::new();
        for harness in HarnessId::BUILT_IN {
            if self
                .active_harnesses
                .is_some_and(|active| !active.contains(&harness))
            {
                continue;
            }
            let count = by_wire.get(harness.wire_value()).copied().unwrap_or(0);
            if count > 0 {
                counts.push((harness, usize_from_i64(count, "indexed harness count")?));
            }
        }
        Ok(counts)
    }

    /// [`Self::tag_counts`] binds no tag, so the name follows its six values and the source.
    fn tag_counts_name_parameter(&self) -> Option<&'static str> {
        self.searched_name.as_ref().map(|_| {
            if self.source_value.is_some() {
                "?8"
            } else {
                "?7"
            }
        })
    }

    /// On and Off counts per tag, plus untagged On and Off counts, under every active page
    /// filter except the tag filter itself.
    fn tag_counts(&self, store: &LibraryStore) -> Result<CachedTagCounts, LibraryError> {
        let source_parameter = self.source_value.as_ref().map(|_| "?7");
        let name_parameter = self.tag_counts_name_parameter();
        let filter_sql = resource_filters(ResourceFilterSql {
            resource_alias: "resource",
            kind_all_parameter: "?1 = 1",
            kind_parameter: "?2",
            kind_operator: self.request.kind_operator,
            search_parameter: "?3",
            name_parameter,
            harness_parameter: "?4",
            harness_operator: self.request.harness_operator,
            harness_inactive: self.harness_inactive,
            exclude_global_parameter: "?5",
            project_parameter: "?6",
            project_lens: self.project_lens,
            global_instruction_sql: GLOBAL_INSTRUCTION_SQL_RESOURCES,
            off_filter: ResourceOffFilter::All,
            tag: None,
            source: source_parameter,
        });
        let kind_all = self.kind_wire.is_none();
        let mut values: Vec<&dyn ToSql> = vec![
            &kind_all,
            &self.kind_wire,
            &self.search_query,
            &self.harness_wire,
            &self.exclude_global_instructions,
            &self.project_id,
        ];
        if self.source_value.is_some() {
            values.push(&self.source_value);
        }
        if self.searched_name.is_some() {
            values.push(&self.searched_name);
        }
        let tagged_sql = format!(
            "SELECT tag.value,
                    EXISTS(SELECT 1 FROM resource_off AS off WHERE off.resource_id = resource.id) AS is_off,
                    COUNT(DISTINCT resource.id)
             FROM resources AS resource, json_each(resource.tags_json) AS tag
             WHERE {filter_sql}
             GROUP BY tag.value, is_off
             ORDER BY tag.value"
        );
        let mut tags: Vec<(String, usize, usize)> = Vec::new();
        for (tag, is_off, count) in super::query_vec(
            &store.connection,
            &tagged_sql,
            values.as_slice(),
            "query indexed tag counts",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )? {
            let count = usize_from_i64(count, "indexed tag count")?;
            if let Some(last) = tags.last_mut().filter(|(name, _, _)| *name == tag) {
                if is_off {
                    last.2 = count;
                } else {
                    last.1 = count;
                }
            } else if is_off {
                tags.push((tag, 0, count));
            } else {
                tags.push((tag, count, 0));
            }
        }
        let untagged_sql = format!(
            "SELECT EXISTS(SELECT 1 FROM resource_off AS off WHERE off.resource_id = resource.id) AS is_off,
                    COUNT(*)
             FROM resources AS resource
             WHERE json_array_length(resource.tags_json) = 0
               AND {filter_sql}
             GROUP BY is_off"
        );
        let (mut untagged_on, mut untagged_off) = (0_usize, 0_usize);
        for (is_off, count) in super::query_vec(
            &store.connection,
            &untagged_sql,
            values.as_slice(),
            "query indexed untagged counts",
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, i64>(1)?)),
        )? {
            let count = usize_from_i64(count, "indexed untagged count")?;
            if is_off {
                untagged_off = count;
            } else {
                untagged_on = count;
            }
        }
        Ok(CachedTagCounts {
            tags,
            untagged_on,
            untagged_off,
        })
    }

    fn cached_counts(
        &self,
        store: &mut LibraryStore,
        key: &FilterKey,
    ) -> Result<PageCounts, LibraryError> {
        let (on_kind_counts, off_kind_counts) =
            if let Some(&counts) = store.page_cache.counts.get(key) {
                counts
            } else {
                let counts = self.kind_counts(store)?;
                if store.page_cache.counts.len() >= MAX_CACHED_FILTERS {
                    store.page_cache.counts.clear();
                }
                store.page_cache.counts.insert(key.clone(), counts);
                counts
            };
        let kind_counts = match self.request.off_filter {
            ResourceOffFilter::All => {
                std::array::from_fn(|index| on_kind_counts[index] + off_kind_counts[index])
            }
            ResourceOffFilter::OnlyOn => on_kind_counts,
            ResourceOffFilter::OnlyOff => off_kind_counts,
        };
        let on_count = self.total_count_from_kinds(on_kind_counts);
        let off_count = self.total_count_from_kinds(off_kind_counts);
        let total_count = self.total_count_from_kinds(kind_counts);
        let harness_key = HarnessCountsKey {
            exclude_global_instructions: self.exclude_global_instructions,
            project_id: self.project_id.map(str::to_owned),
            project_lens: self.project_lens,
            active_harnesses: self.active_harnesses_key.clone(),
        };
        let harness_counts = if let Some(counts) = store.page_cache.harness_counts.get(&harness_key)
        {
            counts.clone()
        } else {
            let counts = self.harness_counts(store)?;
            if store.page_cache.harness_counts.len() >= MAX_CACHED_FILTERS {
                store.page_cache.harness_counts.clear();
            }
            store
                .page_cache
                .harness_counts
                .insert(harness_key, counts.clone());
            counts
        };
        let tag_key = TagCountsKey {
            search_query: self.search_query.clone(),
            kind_wire: self.kind_wire,
            kind_operator: self.request.kind_operator,
            harness_wire: self.harness_wire,
            harness_operator: self.request.harness_operator,
            exclude_global_instructions: self.exclude_global_instructions,
            source: self.source_value.clone(),
            project_id: self.project_id.map(str::to_owned),
            project_lens: self.project_lens,
            active_harnesses: self.active_harnesses_key.clone(),
        };
        let cached_tags = if let Some(counts) = store.page_cache.tag_counts.get(&tag_key) {
            counts.clone()
        } else {
            let counts = self.tag_counts(store)?;
            if store.page_cache.tag_counts.len() >= MAX_CACHED_FILTERS {
                store.page_cache.tag_counts.clear();
            }
            store.page_cache.tag_counts.insert(tag_key, counts.clone());
            counts
        };
        let pick_off = |on: usize, off: usize| match self.request.off_filter {
            ResourceOffFilter::All => on + off,
            ResourceOffFilter::OnlyOn => on,
            ResourceOffFilter::OnlyOff => off,
        };
        let tag_counts = cached_tags
            .tags
            .iter()
            .filter_map(|(tag, on, off)| {
                let count = pick_off(*on, *off);
                (count > 0).then(|| (tag.clone(), count))
            })
            .collect();
        let untagged_count = pick_off(cached_tags.untagged_on, cached_tags.untagged_off);
        Ok(PageCounts {
            total_count,
            on_count,
            off_count,
            kind_counts,
            harness_counts,
            tag_counts,
            untagged_count,
        })
    }

    fn total_count_from_kinds(&self, kind_counts: [usize; 4]) -> usize {
        let sum: usize = kind_counts.iter().sum();
        let Some(index) = self.kind_wire.and_then(resource_kind_index_wire) else {
            return sum;
        };
        match self.request.kind_operator {
            engine::queries::ResourceFilterOperator::Is => kind_counts[index],
            engine::queries::ResourceFilterOperator::IsNot => {
                sum.saturating_sub(kind_counts[index])
            }
        }
    }

    /// The On and Off counts per kind, regardless of the request's Off filter.
    fn kind_counts(&self, store: &LibraryStore) -> Result<([usize; 4], [usize; 4]), LibraryError> {
        let tag_parameter = self.tag_parameter(4);
        let source_parameter = self.source_parameter(4);
        let name_parameter = self.name_parameter(4);
        let sql = format!(
            "SELECT resource.kind,
                    EXISTS(SELECT 1 FROM resource_off AS off WHERE off.resource_id = resource.id) AS is_off,
                    COUNT(*)
             FROM resources AS resource
             WHERE {}
             GROUP BY resource.kind, is_off",
            resource_filters(ResourceFilterSql {
                resource_alias: "resource",
                kind_all_parameter: "1 = 1",
                kind_parameter: "NULL",
                kind_operator: self.request.kind_operator,
                search_parameter: "?1",
                name_parameter: name_parameter.as_deref(),
                harness_parameter: "?2",
                harness_operator: self.request.harness_operator,
                harness_inactive: self.harness_inactive,
                exclude_global_parameter: "?3",
                project_parameter: "?4",
                project_lens: self.project_lens,
                global_instruction_sql: GLOBAL_INSTRUCTION_SQL_RESOURCES,
                off_filter: ResourceOffFilter::All,
                tag: self.tag_filter(tag_parameter.as_deref()),
                source: source_parameter.as_deref(),
            })
        );
        let mut values: Vec<&dyn ToSql> = vec![
            &self.search_query,
            &self.harness_wire,
            &self.exclude_global_instructions,
            &self.project_id,
        ];
        self.push_filter_values(&mut values);
        let mut on_kind_counts = [0; 4];
        let mut off_kind_counts = [0; 4];
        for (kind, is_off, count) in super::query_vec(
            &store.connection,
            &sql,
            values.as_slice(),
            "query indexed kind counts",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )? {
            if let Some(index) = resource_kind_index_wire(&kind) {
                let count = usize_from_i64(count, "indexed kind count")?;
                if is_off {
                    off_kind_counts[index] = count;
                } else {
                    on_kind_counts[index] = count;
                }
            }
        }
        Ok((on_kind_counts, off_kind_counts))
    }

    fn entries(
        &self,
        store: &LibraryStore,
        limit_i64: i64,
        offset_i64: i64,
        seek: Option<&NameCursor>,
    ) -> Result<Vec<ResourceListEntry>, LibraryError> {
        let sql = self.entries_sql();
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
        self.push_filter_values(&mut values);
        super::query_vec(
            &store.connection,
            &sql,
            values.as_slice(),
            "query indexed resource page",
            |row| resource_list_entry_from_row(row, self.request.activity_window),
        )
    }

    fn entries_parameter_count(&self) -> usize {
        let name_cursor = if self.request.sort == ResourceSort::Name {
            2
        } else {
            0
        };
        11 + name_cursor + usize::from(self.ranks_by_relevance())
    }

    fn entries_sql(&self) -> String {
        let tag_parameter = self.tag_parameter(self.entries_parameter_count());
        let source_parameter = self.source_parameter(self.entries_parameter_count());
        let name_parameter = self.name_parameter(self.entries_parameter_count());
        let filter = resource_filters(ResourceFilterSql {
            resource_alias: "resource",
            kind_all_parameter: "?4 = 1",
            kind_parameter: "?5",
            kind_operator: self.request.kind_operator,
            search_parameter: "?6",
            name_parameter: name_parameter.as_deref(),
            harness_parameter: "?7",
            harness_operator: self.request.harness_operator,
            harness_inactive: self.harness_inactive,
            exclude_global_parameter: "?8",
            project_parameter: "?11",
            project_lens: self.project_lens,
            global_instruction_sql: GLOBAL_INSTRUCTION_SQL_RESOURCES,
            off_filter: self.request.off_filter,
            tag: self.tag_filter(tag_parameter.as_deref()),
            source: source_parameter.as_deref(),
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
                    {EDITED_IN_SQL}, listed_revision.created_at_ms,
                    COALESCE(resource.slug, resource.id),
                    (SELECT sources.kind_json
                     FROM upstream_members AS members
                     JOIN upstream_sources AS sources ON sources.source_id = members.source_id
                     WHERE members.resource_id = resource.id)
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

    fn page_ctes(&self, filter: &str) -> (String, String, String) {
        let order_by = resource_sort_order(self.request.sort);
        let relevance = self.ranks_by_relevance();
        let on_before_off = self.orders_on_before_off();
        let off_order = if on_before_off {
            "EXISTS(SELECT 1 FROM resource_off AS off WHERE off.resource_id = resource.id) ASC, "
        } else {
            ""
        };
        let filtered = if relevance {
            // The name itself, then names starting with the query, then `bm25` over the
            // indexed fields with the weights Prompt search uses (no slug column here), then
            // what only the name harnesses use matches.
            let [name, _, description, tags] = domain::text_relevance::FIELD_WEIGHTS;
            format!(
                "ranked AS MATERIALIZED (
                     SELECT rowid AS resource_rowid,
                            bm25(resource_search, {name:?}, {description:?}, {tags:?}) AS relevance
                     FROM resource_search
                     WHERE resource_search MATCH ?6
                 ), filtered AS (
                     SELECT resource.id,
                            CASE WHEN lower(resource.name) = lower(?14) THEN 0
                                 WHEN substr(lower(resource.name), 1, length(?14)) = lower(?14)
                                 THEN 1
                                 WHEN ranked.resource_rowid IS NULL THEN 3
                                 ELSE 2 END AS name_tier,
                            COALESCE(ranked.relevance, 0.0) AS relevance
                     FROM resources AS resource
                     LEFT JOIN ranked ON ranked.resource_rowid = resource.rowid
                     WHERE {filter}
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
                     ORDER BY {off_order}{order}resource.name COLLATE NOCASE ASC, resource.id ASC
                     LIMIT ?9 OFFSET ?10
                 )"
            )
        } else {
            String::new()
        };
        let order_by = if relevance {
            format!("{off_order}selected.name_tier ASC, selected.relevance ASC, {order_by}")
        } else {
            format!("{off_order}{order_by}")
        };
        (filtered, selected, order_by)
    }

    fn ranks_by_relevance(&self) -> bool {
        self.search_query.is_some() && self.request.sort == ResourceSort::Name
    }

    fn orders_on_before_off(&self) -> bool {
        self.search_query.is_some() && self.request.off_filter == ResourceOffFilter::All
    }
}

#[derive(Clone, Copy)]
struct ResourceFilterSql<'a> {
    resource_alias: &'a str,
    kind_all_parameter: &'a str,
    kind_parameter: &'a str,
    kind_operator: engine::queries::ResourceFilterOperator,
    search_parameter: &'a str,
    /// The search as a name harnesses use, matched from the start of any of its words.
    name_parameter: Option<&'a str>,
    harness_parameter: &'a str,
    harness_operator: engine::queries::ResourceFilterOperator,
    harness_inactive: bool,
    exclude_global_parameter: &'a str,
    project_parameter: &'a str,
    project_lens: ProjectLens,
    global_instruction_sql: &'a str,
    off_filter: ResourceOffFilter,
    tag: Option<TagFilterSql<'a>>,
    source: Option<&'a str>,
}

#[derive(Clone, Copy)]
enum TagFilterSql<'a> {
    Tag(&'a str),
    Untagged,
}

/// Whether the name harnesses use (`<plugin>-<slug>`, or the slug) has `parameter` at the start of
/// one of its words. The search index holds neither part.
fn harness_name_match(resource_alias: &str, parameter: &str) -> String {
    format!(
        "OR instr(
             '-' || COALESCE((
                 SELECT json_extract(sources.kind_json, '$.plugin') || '-'
                 FROM upstream_members AS members
                 JOIN upstream_sources AS sources ON sources.source_id = members.source_id
                 WHERE members.resource_id = {resource_alias}.id
             ), '') || COALESCE({resource_alias}.slug, ''),
             '-' || {parameter}
         ) > 0"
    )
}

fn resource_filters(filter: ResourceFilterSql<'_>) -> String {
    let ResourceFilterSql {
        resource_alias,
        kind_all_parameter,
        kind_parameter,
        kind_operator,
        search_parameter,
        name_parameter,
        harness_parameter,
        harness_operator,
        harness_inactive,
        exclude_global_parameter,
        project_parameter,
        project_lens,
        global_instruction_sql,
        off_filter,
        tag,
        source,
    } = filter;
    let global_instruction_sql =
        global_instruction_sql.replace("resources.", &format!("{resource_alias}."));
    let off_filter = match off_filter {
        ResourceOffFilter::All => "1 = 1".to_owned(),
        ResourceOffFilter::OnlyOn => {
            format!("{resource_alias}.id NOT IN (SELECT resource_id FROM resource_off)")
        }
        ResourceOffFilter::OnlyOff => {
            format!("{resource_alias}.id IN (SELECT resource_id FROM resource_off)")
        }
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
    let name_match = name_parameter.map_or_else(String::new, |parameter| {
        harness_name_match(resource_alias, parameter)
    });
    let source_filter = source.map_or_else(
        || "1 = 1".to_owned(),
        |parameter| {
            format!(
                "{resource_alias}.id IN (SELECT resource_id FROM upstream_members
                                         WHERE source_id = {parameter})"
            )
        },
    );
    let kind_comparison = if kind_operator == engine::queries::ResourceFilterOperator::Is {
        "="
    } else {
        "!="
    };
    let harness_filter = if harness_inactive {
        match harness_operator {
            engine::queries::ResourceFilterOperator::Is => format!("({harness_parameter} IS NULL)"),
            engine::queries::ResourceFilterOperator::IsNot => {
                format!("({harness_parameter} IS NOT NULL)")
            }
        }
    } else {
        let harness_negation = if harness_operator == engine::queries::ResourceFilterOperator::Is {
            ""
        } else {
            "NOT"
        };
        format!(
            "({harness_parameter} IS NULL OR {harness_negation} (EXISTS (
                SELECT 1 FROM native_sources AS source
                WHERE source.resource_id = {resource_alias}.id
                  AND source.harness = {harness_parameter}
                  AND source.status != 'missing'
            ) OR EXISTS (
                SELECT 1 FROM installations AS installation
                WHERE installation.resource_id = {resource_alias}.id
                  AND installation.harness = {harness_parameter}
                  AND installation.status NOT IN ('missing', 'not-installed')
            )))"
        )
    };
    format!(
        "({kind_all_parameter} OR {resource_alias}.kind {kind_comparison} {kind_parameter})
         AND ({search_parameter} IS NULL OR {resource_alias}.rowid IN (
             SELECT rowid FROM resource_search WHERE resource_search MATCH {search_parameter}
         ) {name_match})
         AND {harness_filter}
         AND {project_scope_filter}
         AND {off_filter}
         AND {tag_filter}
         AND {source_filter}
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
    let observed_harnesses = row.get::<_, Option<String>>(14)?.map_or_default(|value| {
        let mut wires = value.split(',').collect::<Vec<_>>();
        wires.sort_unstable();
        wires
            .into_iter()
            .filter_map(|wire| HarnessId::parse(wire).ok())
            .collect()
    });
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
    let slug = ResourceSlug::try_new(row.get::<_, String>(22)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(22, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let plugin = row
        .get::<_, Option<String>>(23)?
        .map(|kind_json| super::upstream_sources::marketplace_plugin_of(&kind_json))
        .transpose()
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                23,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?
        .flatten();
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
        plugin,
        loaded_paths: Vec::new(),
        name_taken_in: Vec::new(),
    })
}

type HarnessResourceStatuses = HashMap<String, (Option<SourceStatus>, Option<InstallationStatus>)>;

/// Per page entry: the harnesses with a copy present.
type PageAvailability = HashMap<String, Vec<HarnessId>>;
/// Per page entry: where each harness loads it from at user scope.
type PageLoadedPaths = HashMap<String, Vec<(HarnessId, String)>>;

/// Each page entry's harnesses with a copy present, and where each harness loads it from at
/// user scope (a native source or Kitling's copy), for the name the row shows.
fn resource_harness_availability(
    connection: &Connection,
    entry_count: usize,
    resource_ids_json: &str,
    project_id: Option<&str>,
    active_harnesses: Option<&[HarnessId]>,
) -> Result<(PageAvailability, PageLoadedPaths), LibraryError> {
    if entry_count == 0 || active_harnesses.is_some_and(<[HarnessId]>::is_empty) {
        return Ok((HashMap::new(), HashMap::new()));
    }
    let active = super::authority_metadata::active_harnesses_json(active_harnesses)?;
    // The page's ids arrive as one JSON array so the statement text is fixed and cached; each
    // branch of the union joins on an indexed prefix: `(resource_id, harness, status)` for sources,
    // `(resource_id, target_id)` for receipts.
    let rows = super::query_vec(
        connection,
        "SELECT source.resource_id, source.harness, source.real_path, source.scope = 'user'
         FROM json_each(?1) AS page
         JOIN native_sources AS source
           ON source.resource_id = page.value
         WHERE source.status != 'missing'
           AND (?3 IS NULL OR source.harness IN (SELECT value FROM json_each(?3)))
           AND (?2 IS NULL
             OR source.scope = 'user'
             OR (source.scope = 'project' AND source.project_id = ?2))
         UNION ALL
         SELECT installation.resource_id, installation.harness, installation.artifact_root,
                target.scope = 'user'
         FROM json_each(?1) AS page
         JOIN installations AS installation
           ON installation.resource_id = page.value
         JOIN targets AS target ON target.id = installation.target_id
         WHERE installation.status NOT IN ('missing', 'not-installed')
           AND (?3 IS NULL OR installation.harness IN (SELECT value FROM json_each(?3)))
           AND (?2 IS NULL
             OR target.scope = 'user'
             OR (target.scope = 'project' AND target.project_id = ?2))",
        params![resource_ids_json, project_id, active],
        "query resource harness availability",
        |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<bool>>(3)?,
            ))
        },
    )?;
    let mut present = HashMap::<String, BTreeSet<HarnessId>>::new();
    let mut loaded = HashMap::<String, Vec<(HarnessId, String)>>::new();
    for (resource_id, harness, path, user) in rows {
        let (Some(resource_id), Some(harness)) = (resource_id, harness) else {
            continue;
        };
        let harness = super::stored_harness(&harness)?;
        if let (Some(path), Some(true)) = (path, user) {
            loaded
                .entry(resource_id.clone())
                .or_default()
                .push((harness, path));
        }
        present.entry(resource_id).or_default().insert(harness);
    }
    for paths in loaded.values_mut() {
        paths.sort();
        paths.dedup();
    }
    Ok((
        present
            .into_iter()
            .map(|(resource_id, harnesses)| (resource_id, harnesses.into_iter().collect()))
            .collect(),
        loaded,
    ))
}

fn built_in_harnesses_json() -> Result<&'static str, LibraryError> {
    static JSON: OnceLock<Result<String, String>> = OnceLock::new();
    let encoded = JSON.get_or_init(|| {
        let wires: Vec<&str> = HarnessId::BUILT_IN
            .iter()
            .map(|harness| harness.wire_value())
            .collect();
        serde_json::to_string(&wires).map_err(|source| source.to_string())
    });
    match encoded {
        Ok(json) => Ok(json.as_str()),
        Err(error) => Err(LibraryError::Invalid(format!(
            "could not encode harnesses: {error}"
        ))),
    }
}

fn resource_id_list(entries: &[ResourceListEntry]) -> Result<String, LibraryError> {
    let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
    serde_json::to_string(&ids).map_err(|source| {
        LibraryError::Invalid(format!("could not encode Resource page ids: {source}"))
    })
}

fn harness_resource_statuses(
    connection: &Connection,
    entry_count: usize,
    page: &str,
    harness: HarnessId,
    project_id: Option<&str>,
    active_harnesses: Option<&[HarnessId]>,
) -> Result<HarnessResourceStatuses, LibraryError> {
    if entry_count == 0 || active_harnesses.is_some_and(|active| !active.contains(&harness)) {
        return Ok(HashMap::new());
    }
    let harness = harness.wire_value();
    let mut statuses = HarnessResourceStatuses::with_capacity(entry_count);

    // Rows are ordered most-severe first per Resource; the first status seen for each wins.
    for (resource_id, status) in super::query_vec(
        connection,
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
        params![harness, project_id, page],
        "query harness source statuses",
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )? {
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

    for (resource_id, status) in super::query_vec(
        connection,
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
        params![harness, project_id, page],
        "query harness installation statuses",
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )? {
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

impl LibraryStore {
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
        super::query_vec(
            &self.connection,
            sql,
            values.as_slice(),
            "query Resource identity scan",
            |row| row.get(0),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authoring::ResourceAuthoring;
    use crate::test_support::skill_input;
    use domain::resource::Scope;
    use engine::{
        insights::activity::{ActivityConfidence, ActivityObservation},
        usage::UsageSourceId,
    };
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
        let source_id = UsageSourceId::try_new("test")?;
        store.record_activity_events(
            &[
                ActivityObservation {
                    event_key: "alpha-load".into(),
                    resource_id: alpha.id.clone(),
                    harness: HarnessId::Codex,
                    source_id: source_id.clone(),
                    scope: Some(Scope::User),
                    observed_at_ms: 10,
                    bundle_digest: Some(alpha.bundle_digest.to_string()),
                    confidence: ActivityConfidence::Confirmed,
                    detection_method: "test".into(),
                    instruction_tokens: Some(12),
                },
                ActivityObservation {
                    event_key: "beta-load".into(),
                    resource_id: beta.id.clone(),
                    harness: HarnessId::Codex,
                    source_id,
                    scope: Some(Scope::User),
                    observed_at_ms: 11,
                    bundle_digest: Some(beta.bundle_digest.to_string()),
                    confidence: ActivityConfidence::Confirmed,
                    detection_method: "test".into(),
                    instruction_tokens: Some(24),
                },
            ],
            None,
        )?;

        let first = store.indexed_resource_page(&ResourcePageRequest::new(0, 1, "", None), None)?;
        let second =
            store.indexed_resource_page(&ResourcePageRequest::new(1, 1, "", None), None)?;
        assert_eq!(first.entries.len(), 1);
        assert_eq!(second.entries.len(), 1);
        assert_eq!(first.entries[0].name, "Alpha");
        assert_eq!(second.entries[0].name, "Beta");
        assert_eq!(first.entries[0].insights.load_count, 1);
        assert_eq!(second.entries[0].insights.load_count, 1);
        Ok(())
    }

    #[test]
    fn counts_follow_which_custom_harnesses_are_active() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let alpha = ResourceAuthoring::default()
            .create_resource(root.path(), skill_input("Alpha", "# Alpha"))?;
        let mut store = LibraryStore::open(root.path())?;
        store.connection.execute(
            "INSERT INTO native_sources (resource_id, id, harness, scope, status, real_path)
             VALUES (?1, 'source-1', 'custom:writer', 'user', 'in-sync', '/tmp/alpha')",
            [alpha.id.as_str()],
        )?;
        let writer = HarnessId::Custom(domain::harness::HarnessKey::new("custom:writer")?);
        let reviewer = HarnessId::Custom(domain::harness::HarnessKey::new("custom:reviewer")?);
        let request = ResourcePageRequest {
            harness: Some(writer),
            ..ResourcePageRequest::new(0, 10, "", None)
        };

        let active = store.indexed_resource_page(&request, Some(&[writer]))?;
        let inactive = store.indexed_resource_page(&request, Some(&[reviewer]))?;

        assert_eq!((active.total_count, inactive.total_count), (1, 0));
        Ok(())
    }

    #[test]
    fn listed_rows_carry_their_head() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let authoring = ResourceAuthoring::default();
        let alpha = authoring.create_resource(root.path(), skill_input("Alpha", "# Alpha"))?;
        let head = crate::test_support::head_revision_id(root.path(), alpha.id.as_str())?;
        let mut store = LibraryStore::open(root.path())?;
        let page = store.indexed_resource_page(&ResourcePageRequest::new(0, 10, "", None), None)?;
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
