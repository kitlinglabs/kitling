//! Evidence for the Usage overview, read in a few grouped queries. Storage counts; the engine
//! classifies (`engine::insights::usage_overview`).

use super::SqliteResultExt as _;
use std::collections::{BTreeMap, HashMap, btree_map::Entry};

use domain::{
    harness::HarnessId,
    identifiers::{BundleDigest, ResourceId, RevisionId},
    lineage::Precondition,
    resource::{ResourceKind, Scope},
};
use engine::insights::{
    activity::{ActivityWindow, HarnessSessionCount},
    usage_overview::{
        ContextSnapshot, HarnessAvailability, HarnessFootprint, HarnessLoads, LOAD_BUCKETS,
        OffCopy, OffCopyOrigin, ResourceDelivery, ResourceEvidence, ResourceOrigin,
        UsageOverviewRequest,
    },
};
use rusqlite::{OptionalExtension as _, Transaction, TransactionBehavior, params};

use super::timestamps::timestamp_ms;
use super::{
    LibraryError, LibraryStore, MAX_ACTIVITY_DAY_BUCKETS, sqlite_integer, stored_harness,
    stored_scope, u64_from_i64_sql,
};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StoredUsageEvidence {
    pub resources: Vec<ResourceEvidence>,
    pub sessions: Vec<HarnessSessionCount>,
    pub first_sessions: Vec<(HarnessId, i64)>,
    pub baselines: Vec<ContextSnapshot>,
}

impl LibraryStore {
    /// Nothing is classified here. Reading dates the copies that appeared since the last read
    /// ([`Self::first_seen_with_new_copies`]).
    pub fn usage_evidence(
        &self,
        window: ActivityWindow,
        now_ms: i64,
    ) -> Result<StoredUsageEvidence, LibraryError> {
        self.ensure_library_ready()?;
        let mut resources = self.usage_resources()?;
        self.attach_usage_loads(&mut resources, window, now_ms)?;
        self.attach_usage_load_buckets(&mut resources, window, now_ms)?;
        self.attach_usage_footprints(&mut resources)?;
        self.attach_usage_deliveries(&mut resources)?;
        self.attach_usage_availability(&mut resources, window, now_ms)?;
        Ok(StoredUsageEvidence {
            resources: resources.into_values().collect(),
            sessions: self.usage_session_counts(window, now_ms)?,
            first_sessions: self.usage_first_sessions(now_ms)?,
            baselines: self.usage_context_baselines(
                UsageOverviewRequest::new(window, now_ms).window_start_day_ms(),
            )?,
        })
    }

    /// What each Resource adds to a session before any use, with no history read: the part of
    /// [`Self::usage_evidence`] a daily context snapshot counts. Dates new copies as it does.
    pub fn idle_context_evidence(&self) -> Result<Vec<ResourceEvidence>, LibraryError> {
        self.ensure_library_ready()?;
        let mut resources = self.usage_resources()?;
        self.attach_usage_footprints(&mut resources)?;
        self.attach_usage_deliveries(&mut resources)?;
        Ok(resources.into_values().collect())
    }

    /// Keeps each harness's newest [`MAX_ACTIVITY_DAY_BUCKETS`] days. Machine-local history:
    /// never exported, and removed by Clear history. A day's row holds its last snapshot, and
    /// one that says the same writes nothing.
    pub fn record_context_snapshots(
        &mut self,
        snapshots: &[ContextSnapshot],
    ) -> Result<(), LibraryError> {
        self.ensure_library_ready()?;
        let mut changed = Vec::new();
        for snapshot in snapshots {
            if !self.context_snapshot_is_recorded(snapshot)? {
                changed.push(snapshot);
            }
        }
        if changed.is_empty() {
            return Ok(());
        }
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .context("begin context snapshots")?;
        for snapshot in changed {
            transaction
                .execute(
                    "INSERT INTO usage_context_snapshots
                     (day_start_ms, harness, idle_tokens, listing_chars)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (day_start_ms, harness) DO UPDATE SET
                         idle_tokens = excluded.idle_tokens,
                         listing_chars = excluded.listing_chars",
                    params![
                        snapshot.day_start_ms.max(0),
                        snapshot.harness.wire_value(),
                        sqlite_integer(snapshot.idle_tokens, "context snapshot idle tokens")?,
                        snapshot
                            .listing_chars
                            .map(|chars| sqlite_integer(chars, "context snapshot listing chars"))
                            .transpose()?,
                    ],
                )
                .context("record context snapshot")?;
            transaction
                .execute(
                    "DELETE FROM usage_context_snapshots
                     WHERE harness = ?1
                       AND day_start_ms NOT IN (
                           SELECT day_start_ms FROM usage_context_snapshots
                           WHERE harness = ?1
                           ORDER BY day_start_ms DESC
                           LIMIT ?2
                       )",
                    params![
                        snapshot.harness.wire_value(),
                        i64::try_from(MAX_ACTIVITY_DAY_BUCKETS).unwrap_or(i64::MAX),
                    ],
                )
                .context("trim context snapshots")?;
        }
        transaction.commit().context("commit context snapshots")
    }

    fn context_snapshot_is_recorded(
        &self,
        snapshot: &ContextSnapshot,
    ) -> Result<bool, LibraryError> {
        let idle_tokens = sqlite_integer(snapshot.idle_tokens, "context snapshot idle tokens")?;
        let listing_chars = snapshot
            .listing_chars
            .map(|chars| sqlite_integer(chars, "context snapshot listing chars"))
            .transpose()?;
        self.connection
            .prepare_cached(
                "SELECT EXISTS (
                     SELECT 1 FROM usage_context_snapshots
                     WHERE day_start_ms = ?1 AND harness = ?2
                       AND idle_tokens = ?3 AND listing_chars IS ?4
                 )",
            )
            .and_then(|mut statement| {
                statement.query_row(
                    params![
                        snapshot.day_start_ms.max(0),
                        snapshot.harness.wire_value(),
                        idle_tokens,
                        listing_chars,
                    ],
                    |row| row.get(0),
                )
            })
            .context("compare context snapshot")
    }

    fn usage_first_sessions(&self, now_ms: i64) -> Result<Vec<(HarnessId, i64)>, LibraryError> {
        let rows = super::query_vec(
            &self.connection,
            "SELECT harness, MIN(started_at_ms)
             FROM usage_sessions
             WHERE started_at_ms <= ?1
             GROUP BY harness
             ORDER BY harness",
            params![now_ms],
            "query first usage sessions",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )?;
        let mut first_sessions = Vec::with_capacity(rows.len());
        for (harness, started_at_ms) in rows {
            first_sessions.push((stored_harness(&harness)?, started_at_ms));
        }
        Ok(first_sessions)
    }

    fn usage_context_baselines(
        &self,
        from_day_ms: Option<i64>,
    ) -> Result<Vec<ContextSnapshot>, LibraryError> {
        let rows = super::query_vec(
            &self.connection,
            "SELECT snapshot.harness, snapshot.day_start_ms, snapshot.idle_tokens,
                    snapshot.listing_chars
             FROM usage_context_snapshots AS snapshot
             WHERE snapshot.day_start_ms = (
                 SELECT MIN(earliest.day_start_ms) FROM usage_context_snapshots AS earliest
                 WHERE earliest.harness = snapshot.harness
                   AND (?1 IS NULL OR earliest.day_start_ms >= ?1)
             )
             ORDER BY snapshot.harness",
            params![from_day_ms],
            "query context baselines",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    u64_from_i64_sql(row.get(2)?, 2)?,
                    row.get::<_, Option<i64>>(3)?
                        .map(|chars| u64_from_i64_sql(chars, 3))
                        .transpose()?,
                ))
            },
        )?;
        let mut baselines = Vec::with_capacity(rows.len());
        for (harness, day_start_ms, idle_tokens, listing_chars) in rows {
            baselines.push(ContextSnapshot {
                harness: stored_harness(&harness)?,
                day_start_ms,
                idle_tokens,
                listing_chars,
            });
        }
        Ok(baselines)
    }

    /// Keep: Usage stops suggesting each Resource for deletion while its head stays at the given
    /// digest. Machine-local, and Clear history leaves it, since it is a decision rather than
    /// history. A digest no longer at the head is a [`LibraryError::Conflict`] for that Resource
    /// alone: the user decided on content that has changed.
    pub fn keep_resources(
        &mut self,
        kept: &[engine::mutations::KeptResource],
        kept_at_ms: i64,
    ) -> Result<Vec<Result<(), LibraryError>>, LibraryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("begin keep")?;
        let mut results = Vec::with_capacity(kept.len());
        for engine::mutations::KeptResource {
            resource_id,
            bundle_digest,
        } in kept
        {
            let head: Option<String> = transaction
                .query_row(
                    "SELECT revision.bundle_digest
                     FROM resource_heads AS head
                     JOIN resource_revisions AS revision ON revision.revision_id = head.revision_id
                     WHERE head.resource_id = ?1",
                    params![resource_id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .context("read kept Resource head")?;
            let result = match head {
                None => Err(LibraryError::NotFound(format!(
                    "resource {resource_id} was not found"
                ))),
                Some(head) if head != bundle_digest.as_str() => Err(LibraryError::Conflict(
                    format!("resource {resource_id} changed since it was shown"),
                )),
                Some(_) => {
                    transaction
                        .execute(
                            "INSERT INTO usage_keeps (resource_id, bundle_digest, kept_at_ms)
                             VALUES (?1, ?2, ?3)
                             ON CONFLICT (resource_id) DO UPDATE
                             SET bundle_digest = excluded.bundle_digest,
                                 kept_at_ms = excluded.kept_at_ms",
                            params![
                                resource_id.as_str(),
                                bundle_digest.as_str(),
                                kept_at_ms.max(0)
                            ],
                        )
                        .context("record keep")?;
                    Ok(())
                }
            };
            results.push(result);
        }
        transaction.commit().context("commit keep")?;
        Ok(results)
    }

    pub fn unkeep_resources(&mut self, resource_ids: &[ResourceId]) -> Result<(), LibraryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("begin unkeep")?;
        for resource_id in resource_ids {
            transaction
                .execute(
                    "DELETE FROM usage_keeps WHERE resource_id = ?1",
                    params![resource_id.as_str()],
                )
                .context("remove keep")?;
        }
        transaction.commit().context("commit unkeep")
    }

    pub fn kept_bundle_digest(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Option<String>, LibraryError> {
        self.connection
            .query_row(
                "SELECT bundle_digest FROM usage_keeps WHERE resource_id = ?1",
                params![resource_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .context("read keep")
    }

    fn usage_resources(&self) -> Result<BTreeMap<String, ResourceEvidence>, LibraryError> {
        let rows = super::query_vec(
            &self.connection,
            "SELECT resource.id, resource.name, resource.kind, head.revision_id,
                    revision.bundle_digest, source.kind,
                    json_extract(resource.payload_json, '$.createdAt'),
                    (SELECT MIN(first.created_at_ms) FROM resource_revisions AS first
                     WHERE first.resource_id = resource.id),
                    keep.bundle_digest,
                    EXISTS(SELECT 1 FROM resource_off AS off
                           WHERE off.resource_id = resource.id),
                    resource.kind IN ('skill', 'command')
                        AND COALESCE(json_extract(resource.payload_json,
                                                  '$.invocationPolicy.allowModelInvocation'),
                                     0) = 0
             FROM resources AS resource
             JOIN resource_heads AS head ON head.resource_id = resource.id
             JOIN resource_revisions AS revision ON revision.revision_id = head.revision_id
             LEFT JOIN upstream_members AS member ON member.resource_id = resource.id
             LEFT JOIN upstream_sources AS source ON source.source_id = member.source_id
             LEFT JOIN usage_keeps AS keep ON keep.resource_id = resource.id
             ORDER BY resource.id",
            [],
            "query usage resources",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, bool>(9)?,
                    row.get::<_, bool>(10)?,
                ))
            },
        )?;
        let mut resources = BTreeMap::new();
        for (
            id,
            name,
            kind,
            head,
            digest,
            origin,
            created_at,
            first_revision_ms,
            kept,
            off,
            automatic_invocation_off,
        ) in rows
        {
            let invalid = |field: &str| {
                LibraryError::Invalid(format!("indexed Resource {id} has an invalid {field}"))
            };
            let evidence = ResourceEvidence {
                resource_id: ResourceId::try_new(id.as_str()).map_err(|_| invalid("id"))?,
                name,
                kind: ResourceKind::from_wire(&kind).ok_or_else(|| invalid("kind"))?,
                origin: match origin.as_deref() {
                    None => ResourceOrigin::Local,
                    Some("kitling-catalog") => ResourceOrigin::Catalog,
                    Some("git") => ResourceOrigin::Git,
                    Some("marketplace") => ResourceOrigin::Marketplace,
                    Some(_) => return Err(invalid("upstream source kind")),
                },
                precondition: Precondition::HeadAndBundle {
                    head: RevisionId::try_new(head).map_err(|_| invalid("head revision"))?,
                    bundle_digest: BundleDigest::try_new(digest)
                        .map_err(|_| invalid("bundle digest"))?,
                },
                // An unreadable timestamp is unknown, which never holds a Resource back as new.
                created_at_ms: created_at.map_or(first_revision_ms, |value| {
                    timestamp_ms(&value, "createdAt").ok()
                }),
                deliveries: Vec::new(),
                availability: Vec::new(),
                loads: Vec::new(),
                last_loaded_at_ms: None,
                load_buckets: Vec::new(),
                footprints: Vec::new(),
                // The index holds no file content: the backend counts an Instruction's lines.
                instruction_lines: None,
                kept_bundle_digest: kept
                    .map(|kept| BundleDigest::try_new(kept).map_err(|_| invalid("kept digest")))
                    .transpose()?,
                off,
                automatic_invocation_off,
                off_copies: Vec::new(),
            };
            resources.insert(id, evidence);
        }
        Ok(resources)
    }

    fn attach_usage_loads(
        &self,
        resources: &mut BTreeMap<String, ResourceEvidence>,
        window: ActivityWindow,
        now_ms: i64,
    ) -> Result<(), LibraryError> {
        for (resource_id, harness, loads, days, last_in_window, last_ever) in super::query_vec(
            &self.connection,
            "SELECT resource_id, harness,
                    COALESCE(SUM(?1 IS NULL OR observed_at_ms >= ?1), 0),
                    COUNT(DISTINCT CASE WHEN ?1 IS NULL OR observed_at_ms >= ?1
                                        THEN observed_at_ms / 86400000 END),
                    MAX(CASE WHEN ?1 IS NULL OR observed_at_ms >= ?1
                             THEN observed_at_ms END),
                    MAX(observed_at_ms)
             FROM resource_activity_events
             WHERE observed_at_ms <= ?2
             GROUP BY resource_id, harness
             ORDER BY resource_id, harness",
            params![window.cutoff_ms(now_ms), now_ms],
            "query usage loads",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    u64_from_i64_sql(row.get(2)?, 2)?,
                    u64_from_i64_sql(row.get(3)?, 3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )? {
            let Some(resource) = resources.get_mut(&resource_id) else {
                continue;
            };
            resource.last_loaded_at_ms = resource.last_loaded_at_ms.max(Some(last_ever));
            if let Some(last_at_ms) = last_in_window.filter(|_| loads > 0) {
                resource.loads.push(HarnessLoads {
                    harness: stored_harness(&harness)?,
                    loads,
                    days,
                    last_at_ms,
                });
            }
        }
        Ok(())
    }

    fn attach_usage_load_buckets(
        &self,
        resources: &mut BTreeMap<String, ResourceEvidence>,
        window: ActivityWindow,
        now_ms: i64,
    ) -> Result<(), LibraryError> {
        let Some(cutoff_ms) = window.cutoff_ms(now_ms) else {
            return Ok(());
        };
        let buckets = i64::try_from(LOAD_BUCKETS).unwrap_or(i64::MAX);
        for (resource_id, bucket, loads) in super::query_vec(
            &self.connection,
            "SELECT resource_id, ((observed_at_ms - ?1) * ?3) / (?2 - ?1 + 1), COUNT(*)
             FROM resource_activity_events
             WHERE observed_at_ms >= ?1 AND observed_at_ms <= ?2
             GROUP BY 1, 2
             ORDER BY 1, 2",
            params![cutoff_ms, now_ms, buckets],
            "query usage load buckets",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    u64_from_i64_sql(row.get(1)?, 1)?,
                    u64_from_i64_sql(row.get(2)?, 2)?,
                ))
            },
        )? {
            let Some(resource) = resources.get_mut(&resource_id) else {
                continue;
            };
            if resource.load_buckets.is_empty() {
                resource.load_buckets = vec![0; LOAD_BUCKETS];
            }
            let slot = usize::try_from(bucket)
                .map_or(LOAD_BUCKETS - 1, |bucket| bucket.min(LOAD_BUCKETS - 1));
            resource.load_buckets[slot] = resource.load_buckets[slot].saturating_add(loads);
        }
        Ok(())
    }

    fn attach_usage_footprints(
        &self,
        resources: &mut BTreeMap<String, ResourceEvidence>,
    ) -> Result<(), LibraryError> {
        let optional_u64 = |row: &rusqlite::Row<'_>, column| {
            row.get::<_, Option<i64>>(column)?
                .map(|value| u64_from_i64_sql(value, column))
                .transpose()
        };
        for (resource_id, harness, scope, listing_tokens, listing_chars, per_use_tokens) in
            super::query_vec(
                &self.connection,
                "SELECT footprint.resource_id, footprint.harness, footprint.scope,
                        MAX(footprint.listing_tokens), MAX(footprint.listing_chars),
                        MAX(footprint.instruction_tokens)
                 FROM resource_token_footprints AS footprint
                 JOIN resource_heads AS head ON head.resource_id = footprint.resource_id
                 JOIN resource_revisions AS revision ON revision.revision_id = head.revision_id
                 WHERE revision.bundle_digest = footprint.bundle_digest
                 GROUP BY footprint.resource_id, footprint.harness, footprint.scope
                 ORDER BY footprint.resource_id, footprint.harness, footprint.scope",
                [],
                "query usage footprints",
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        optional_u64(row, 3)?,
                        optional_u64(row, 4)?,
                        u64_from_i64_sql(row.get(5)?, 5)?,
                    ))
                },
            )?
        {
            let Some(resource) = resources.get_mut(&resource_id) else {
                continue;
            };
            resource.footprints.push(HarnessFootprint {
                harness: stored_harness(&harness)?,
                scope: stored_scope(&scope)?,
                listing_tokens,
                listing_chars,
                per_use_tokens,
            });
        }
        Ok(())
    }

    /// Mirrors the Library list's availability, one delivery per harness and scope.
    fn attach_usage_deliveries(
        &self,
        resources: &mut BTreeMap<String, ResourceEvidence>,
    ) -> Result<(), LibraryError> {
        let superseded = self.superseded_instruction_files()?;
        let mut copies = Vec::new();
        for (resource_id, harness, scope, path, is_install) in super::query_vec(
            &self.connection,
            "SELECT source.resource_id, source.harness, source.scope, source.real_path, 0
             FROM native_sources AS source
             WHERE source.status != 'missing'
             UNION
             SELECT installation.resource_id, installation.harness, installation.scope,
                    installation.artifact_root, 1
             FROM installations AS installation
             WHERE installation.status NOT IN ('missing', 'not-installed')
             ORDER BY 1, 2, 3, 5",
            [],
            "query usage deliveries",
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            },
        )? {
            let (Some(resource_id), Some(harness), Some(scope)) = (resource_id, harness, scope)
            else {
                continue;
            };
            let Some(resource) = resources.get_mut(&resource_id) else {
                continue;
            };
            let harness = stored_harness(&harness)?;
            let scope = stored_scope(&scope)?;
            // The harness loads that file once, as the Instruction whose content it has.
            if path
                .as_deref()
                .is_some_and(|path| superseded.holds(&resource_id, harness, scope, path))
            {
                continue;
            }
            if resource.off {
                let origin = if is_install {
                    OffCopyOrigin::ModifiedCopy
                } else {
                    OffCopyOrigin::UserCopy
                };
                if !resource
                    .off_copies
                    .iter()
                    .any(|known| known.harness == harness && known.path == path)
                {
                    resource.off_copies.push(OffCopy {
                        harness,
                        origin,
                        path: path.clone(),
                    });
                }
            }
            // Rows arrive ordered by Resource, harness and scope, so a group is adjacent.
            if !resource
                .deliveries
                .last()
                .is_some_and(|delivery| delivery.harness == harness && delivery.scope == scope)
            {
                resource.deliveries.push(ResourceDelivery {
                    harness,
                    scope,
                    since_ms: None,
                });
            }
            if let Some(path) = path {
                copies.push(DeliveredCopy {
                    resource_id,
                    harness,
                    scope,
                    path,
                });
            }
        }
        let first_seen = self.first_seen_with_new_copies(copies)?;
        for resource in resources.values_mut() {
            for delivery in &mut resource.deliveries {
                delivery.since_ms = first_seen_at(
                    &first_seen,
                    resource.resource_id.as_str(),
                    delivery.harness,
                    delivery.scope,
                );
            }
        }
        Ok(())
    }

    /// The first-seen times, after dating each of `copies` by its file. A file already dated by
    /// this store is not looked at again, and nothing is written unless one moves a time earlier.
    fn first_seen_with_new_copies(
        &self,
        copies: Vec<DeliveredCopy>,
    ) -> Result<FirstSeenTimes, LibraryError> {
        let mut first_seen = self.all_usage_first_seen()?;
        let mut dated = self.dated_copies.borrow_mut();
        let mut births = Vec::new();
        for copy in copies {
            let known = first_seen_at(&first_seen, &copy.resource_id, copy.harness, copy.scope);
            if known.is_some() && dated.contains(&copy) {
                continue;
            }
            let Some(born_ms) = file_birth_ms(&copy.path) else {
                continue;
            };
            if known.is_none_or(|known| born_ms < known) {
                births.push((copy.clone(), born_ms));
            }
            dated.insert(copy);
        }
        drop(dated);
        if !births.is_empty() {
            self.record_usage_first_seen(&births)?;
            first_seen = self.all_usage_first_seen()?;
        }
        Ok(first_seen)
    }

    fn all_usage_first_seen(&self) -> Result<FirstSeenTimes, LibraryError> {
        let mut first_seen = FirstSeenTimes::new();
        for (resource_id, harness, scope, first_seen_ms) in super::query_vec(
            &self.connection,
            "SELECT resource_id, harness, scope, first_seen_ms FROM usage_first_seen",
            [],
            "read first-seen times",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )? {
            first_seen.entry(resource_id).or_default().push((
                stored_harness(&harness)?,
                stored_scope(&scope)?,
                first_seen_ms,
            ));
        }
        Ok(first_seen)
    }
}

type FirstSeenTimes = HashMap<String, Vec<(HarnessId, Scope, i64)>>;

fn first_seen_at(
    first_seen: &FirstSeenTimes,
    resource_id: &str,
    harness: HarnessId,
    scope: Scope,
) -> Option<i64> {
    first_seen
        .get(resource_id)?
        .iter()
        .find(|(seen_harness, seen_scope, _)| *seen_harness == harness && *seen_scope == scope)
        .map(|(_, _, first_seen_ms)| *first_seen_ms)
}

/// One file or folder a harness has a Resource in.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct DeliveredCopy {
    resource_id: String,
    harness: HarnessId,
    scope: Scope,
    path: String,
}

impl LibraryStore {
    /// A time only ever moves earlier, so a file Kitling rewrites or moves never makes a Resource
    /// new again. Machine-local and kept by Clear history.
    fn record_usage_first_seen(&self, births: &[(DeliveredCopy, i64)]) -> Result<(), LibraryError> {
        let transaction =
            Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)
                .context("begin first-seen times")?;
        {
            let mut statement = transaction
                .prepare_cached(
                    "INSERT INTO usage_first_seen (resource_id, harness, scope, first_seen_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (resource_id, harness, scope) DO UPDATE
                     SET first_seen_ms = MIN(first_seen_ms, excluded.first_seen_ms)",
                )
                .context("prepare first-seen times")?;
            for (copy, born_ms) in births {
                statement
                    .execute(params![
                        copy.resource_id,
                        copy.harness.wire_value(),
                        copy.scope.wire_value(),
                        (*born_ms).max(0),
                    ])
                    .context("record first-seen time")?;
            }
        }
        transaction.commit().context("commit first-seen times")
    }

    pub fn usage_first_seen_ms(
        &self,
        resource_id: &ResourceId,
        harness: HarnessId,
        scope: Scope,
    ) -> Result<Option<i64>, LibraryError> {
        self.connection
            .prepare_cached(
                "SELECT first_seen_ms FROM usage_first_seen
                 WHERE resource_id = ?1 AND harness = ?2 AND scope = ?3",
            )
            .and_then(|mut statement| {
                statement
                    .query_row(
                        params![
                            resource_id.as_str(),
                            harness.wire_value(),
                            scope.wire_value()
                        ],
                        |row| row.get(0),
                    )
                    .optional()
            })
            .context("read first-seen time")
    }

    /// When each session of `harness` in the window started, earliest first.
    fn session_starts_ms(
        &self,
        harness: &str,
        cutoff_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<Vec<i64>, LibraryError> {
        super::query_vec(
            &self.connection,
            "SELECT started_at_ms FROM usage_sessions
             WHERE harness = ?1 AND started_at_ms >= COALESCE(?2, 0) AND started_at_ms <= ?3
             ORDER BY started_at_ms",
            params![harness, cutoff_ms, now_ms],
            "query session starts",
            |row| row.get(0),
        )
    }

    /// A Resource was exposed to every session since it was first seen, whichever Resources that
    /// session offered. Those are counted from one read per harness: counting in SQL walks the
    /// harness's sessions again for every Resource.
    fn attach_usage_availability(
        &self,
        resources: &mut BTreeMap<String, ResourceEvidence>,
        window: ActivityWindow,
        now_ms: i64,
    ) -> Result<(), LibraryError> {
        let cutoff_ms = window.cutoff_ms(now_ms);
        let mut starts_ms = BTreeMap::<String, Vec<i64>>::new();
        for (resource_id, harness, offered_sessions, first_seen_ms) in super::query_vec(
            &self.connection,
            "SELECT resource_id, harness, SUM(offered), MAX(first_seen_ms)
             FROM (
                 SELECT offer.resource_id AS resource_id, session.harness AS harness,
                        COUNT(*) AS offered, NULL AS first_seen_ms
                 FROM usage_session_offers AS offer
                 JOIN usage_sessions AS session ON session.session_key = offer.session_key
                 WHERE (?1 IS NULL OR session.started_at_ms >= ?1)
                   AND session.started_at_ms <= ?2
                 GROUP BY offer.resource_id, session.harness
                 UNION ALL
                 SELECT resource_id, harness, 0, first_seen_ms
                 FROM usage_first_seen
                 WHERE scope = ?3
             )
             GROUP BY resource_id, harness
             ORDER BY resource_id, harness",
            params![cutoff_ms, now_ms, Scope::User.wire_value()],
            "query usage availability",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    u64_from_i64_sql(row.get(2)?, 2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            },
        )? {
            let Some(resource) = resources.get_mut(&resource_id) else {
                continue;
            };
            let stored = stored_harness(&harness)?;
            let exposed_sessions = match first_seen_ms {
                None => None,
                Some(first_seen_ms) => {
                    let starts_ms = match starts_ms.entry(harness) {
                        Entry::Occupied(known) => known.into_mut(),
                        Entry::Vacant(unread) => {
                            let read = self.session_starts_ms(unread.key(), cutoff_ms, now_ms)?;
                            unread.insert(read)
                        }
                    };
                    let before = starts_ms.partition_point(|start| *start < first_seen_ms);
                    Some((starts_ms.len() - before) as u64)
                }
            };
            resource.availability.push(HarnessAvailability {
                harness: stored,
                offered_sessions,
                exposed_sessions,
            });
        }
        Ok(())
    }
}

fn file_birth_ms(path: &str) -> Option<i64> {
    let created = std::fs::metadata(path).ok()?.created().ok()?;
    let since_epoch = created.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since_epoch.as_millis()).ok()
}
