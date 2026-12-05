//! Evidence for the Usage overview, read in a few grouped queries. Storage counts; the engine
//! classifies (`engine::insights::usage_overview`).

use std::collections::{BTreeMap, HashMap};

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
        ResourceDelivery, ResourceEvidence, ResourceOrigin, UsageOverviewRequest,
    },
};
use rusqlite::{OptionalExtension as _, Transaction, TransactionBehavior, params};

use super::timestamps::timestamp_ms;
use super::{
    LibraryError, LibraryStore, MAX_ACTIVITY_DAY_BUCKETS, sqlite_error, sqlite_integer,
    u64_from_i64_sql,
};

/// The storage half of a Usage evidence set: per-Resource evidence and per-harness session
/// counts. Usage support, coverage, and listing budgets come from the harness adapters.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StoredUsageEvidence {
    /// One entry per Resource with a head revision, in id order.
    pub resources: Vec<ResourceEvidence>,
    /// Sessions per harness in the window; harnesses without sessions are omitted.
    pub sessions: Vec<HarnessSessionCount>,
    /// Per harness, the start of the earliest session ever recorded up to the window's end, in
    /// harness order; harnesses without sessions are omitted.
    pub first_sessions: Vec<(HarnessId, i64)>,
    /// Per harness, the earliest context snapshot from the window start's day on (the oldest
    /// for the lifetime window). The engine decides whether it is near enough to be a baseline.
    pub baselines: Vec<ContextSnapshot>,
}

impl LibraryStore {
    /// Reads the Usage evidence for `window` ending at `now_ms`: each Resource's identity,
    /// origin, head precondition, creation time, deliveries (present native sources and
    /// installed receipts, with their scope and when Kitling first saw them there), loads per
    /// harness, newest load, current rendered footprints, and the sessions that offered it or
    /// started once Kitling first saw it, plus sessions per harness, each harness's first
    /// recorded session, and the context snapshot nearest the window start. Nothing is
    /// classified here.
    ///
    /// Reading records first-seen times ([`Self::record_usage_first_seen`]) before it reads
    /// them back, so the first read after a file appears is the one that dates it.
    ///
    /// # Errors
    ///
    /// Returns a storage error when a query fails or a stored identity, kind, scope, or digest
    /// is invalid.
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

    /// Records the day's idle context per harness, replacing an earlier scan's row for the same
    /// day and harness, then keeps only each harness's newest [`MAX_ACTIVITY_DAY_BUCKETS`] days.
    /// Machine-local history: never exported, and removed by Clear history.
    ///
    /// # Errors
    ///
    /// Returns a storage error when a value is out of range or the transaction cannot commit.
    pub fn record_context_snapshots(
        &mut self,
        snapshots: &[ContextSnapshot],
    ) -> Result<(), LibraryError> {
        self.ensure_library_ready()?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin context snapshots", source))?;
        for snapshot in snapshots {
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
                .map_err(|source| sqlite_error("record context snapshot", source))?;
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
                .map_err(|source| sqlite_error("trim context snapshots", source))?;
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit context snapshots", source))
    }

    /// Per harness, the start of the earliest session recorded up to `now_ms`, in harness order.
    fn usage_first_sessions(&self, now_ms: i64) -> Result<Vec<(HarnessId, i64)>, LibraryError> {
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT harness, MIN(started_at_ms)
                 FROM usage_sessions
                 WHERE started_at_ms <= ?1
                 GROUP BY harness
                 ORDER BY harness",
            )
            .map_err(|source| sqlite_error("prepare first usage sessions", source))?;
        let rows = statement
            .query_map(params![now_ms], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|source| sqlite_error("query first usage sessions", source))?;
        let mut first_sessions = Vec::new();
        for row in rows {
            let (harness, started_at_ms) =
                row.map_err(|source| sqlite_error("decode first usage session", source))?;
            first_sessions.push((parse_harness(&harness)?, started_at_ms));
        }
        Ok(first_sessions)
    }

    /// Per harness, the earliest snapshot on or after `from_day_ms` (every snapshot when
    /// `None`), in harness order.
    fn usage_context_baselines(
        &self,
        from_day_ms: Option<i64>,
    ) -> Result<Vec<ContextSnapshot>, LibraryError> {
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT snapshot.harness, snapshot.day_start_ms, snapshot.idle_tokens,
                        snapshot.listing_chars
                 FROM usage_context_snapshots AS snapshot
                 WHERE snapshot.day_start_ms = (
                     SELECT MIN(earliest.day_start_ms) FROM usage_context_snapshots AS earliest
                     WHERE earliest.harness = snapshot.harness
                       AND (?1 IS NULL OR earliest.day_start_ms >= ?1)
                 )
                 ORDER BY snapshot.harness",
            )
            .map_err(|source| sqlite_error("prepare context baselines", source))?;
        let rows = statement
            .query_map(params![from_day_ms], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    u64_from_i64_sql(row.get(2)?, 2)?,
                    row.get::<_, Option<i64>>(3)?
                        .map(|chars| u64_from_i64_sql(chars, 3))
                        .transpose()?,
                ))
            })
            .map_err(|source| sqlite_error("query context baselines", source))?;
        let mut baselines = Vec::new();
        for row in rows {
            let (harness, day_start_ms, idle_tokens, listing_chars) =
                row.map_err(|source| sqlite_error("decode context baseline", source))?;
            baselines.push(ContextSnapshot {
                harness: parse_harness(&harness)?,
                day_start_ms,
                idle_tokens,
                listing_chars,
            });
        }
        Ok(baselines)
    }

    /// Keep: records that Usage stops suggesting each Resource of `kept` for deletion while its
    /// head stays at the bundle digest given with it, replacing an earlier Keep, in one
    /// transaction. Machine-local: never exported, and Clear history leaves it, since it is a
    /// decision rather than history. Each Resource stands on its own: its result, in order, is
    /// [`LibraryError::NotFound`] for an unknown Resource or [`LibraryError::Conflict`] when the
    /// digest is no longer its head's (the user decided on content that has changed), and the
    /// rest are kept.
    ///
    /// # Errors
    ///
    /// Returns a storage error, and then none is kept.
    pub fn keep_resources(
        &mut self,
        kept: &[engine::mutations::KeptResource],
        kept_at_ms: i64,
    ) -> Result<Vec<Result<(), LibraryError>>, LibraryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin keep", source))?;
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
                .map_err(|source| sqlite_error("read kept Resource head", source))?;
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
                        .map_err(|source| sqlite_error("record keep", source))?;
                    Ok(())
                }
            };
            results.push(result);
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit keep", source))?;
        Ok(results)
    }

    /// Takes back the Keeps of `resource_ids` in one transaction, so Usage judges them again.
    /// One not kept is left as it is.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be removed, and then none is.
    pub fn unkeep_resources(&mut self, resource_ids: &[ResourceId]) -> Result<(), LibraryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin unkeep", source))?;
        for resource_id in resource_ids {
            transaction
                .execute(
                    "DELETE FROM usage_keeps WHERE resource_id = ?1",
                    params![resource_id.as_str()],
                )
                .map_err(|source| sqlite_error("remove keep", source))?;
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit unkeep", source))
    }

    /// The bundle digest `resource_id` was kept at, if it is kept.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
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
            .map_err(|source| sqlite_error("read keep", source))
    }

    /// Every Resource with a head: name, kind, head precondition, upstream origin, creation
    /// time (its payload's `createdAt`, else its first revision's timestamp), and the digest a
    /// Keep was recorded at.
    fn usage_resources(&self) -> Result<BTreeMap<String, ResourceEvidence>, LibraryError> {
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT resource.id, resource.name, resource.kind, head.revision_id,
                        revision.bundle_digest, source.kind,
                        json_extract(resource.payload_json, '$.createdAt'),
                        (SELECT MIN(first.created_at_ms) FROM resource_revisions AS first
                         WHERE first.resource_id = resource.id),
                        keep.bundle_digest,
                        EXISTS(SELECT 1 FROM resource_off AS off
                               WHERE off.resource_id = resource.id)
                 FROM resources AS resource
                 JOIN resource_heads AS head ON head.resource_id = resource.id
                 JOIN resource_revisions AS revision ON revision.revision_id = head.revision_id
                 LEFT JOIN upstream_members AS member ON member.resource_id = resource.id
                 LEFT JOIN upstream_sources AS source ON source.source_id = member.source_id
                 LEFT JOIN usage_keeps AS keep ON keep.resource_id = resource.id
                 ORDER BY resource.id",
            )
            .map_err(|source| sqlite_error("prepare usage resources", source))?;
        let rows = statement
            .query_map([], |row| {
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
                ))
            })
            .map_err(|source| sqlite_error("query usage resources", source))?;
        let mut resources = BTreeMap::new();
        for row in rows {
            let (id, name, kind, head, digest, origin, created_at, first_revision_ms, kept, off) =
                row.map_err(|source| sqlite_error("decode usage resource", source))?;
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
            };
            resources.insert(id, evidence);
        }
        Ok(resources)
    }

    /// Loads per Resource and harness in the window, and the newest load ever recorded up to
    /// `now_ms`, in one grouped pass over the activity index.
    fn attach_usage_loads(
        &self,
        resources: &mut BTreeMap<String, ResourceEvidence>,
        window: ActivityWindow,
        now_ms: i64,
    ) -> Result<(), LibraryError> {
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT resource_id, harness,
                        COALESCE(SUM(?1 IS NULL OR observed_at_ms >= ?1), 0),
                        MAX(CASE WHEN ?1 IS NULL OR observed_at_ms >= ?1
                                 THEN observed_at_ms END),
                        MAX(observed_at_ms)
                 FROM resource_activity_events
                 WHERE observed_at_ms <= ?2
                 GROUP BY resource_id, harness
                 ORDER BY resource_id, harness",
            )
            .map_err(|source| sqlite_error("prepare usage loads", source))?;
        let rows = statement
            .query_map(params![window.cutoff_ms(now_ms), now_ms], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    u64_from_i64_sql(row.get(2)?, 2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|source| sqlite_error("query usage loads", source))?;
        for row in rows {
            let (resource_id, harness, loads, last_in_window, last_ever) =
                row.map_err(|source| sqlite_error("decode usage loads", source))?;
            let Some(resource) = resources.get_mut(&resource_id) else {
                continue;
            };
            resource.last_loaded_at_ms = resource.last_loaded_at_ms.max(Some(last_ever));
            if let Some(last_at_ms) = last_in_window.filter(|_| loads > 0) {
                resource.loads.push(HarnessLoads {
                    harness: parse_harness(&harness)?,
                    loads,
                    last_at_ms,
                });
            }
        }
        Ok(())
    }

    /// Loads per Resource in each of [`LOAD_BUCKETS`] equal slices of the window, oldest first,
    /// across every harness. Left empty for a Resource without loads and for a window with no
    /// start.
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
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT resource_id, ((observed_at_ms - ?1) * ?3) / (?2 - ?1 + 1), COUNT(*)
                 FROM resource_activity_events
                 WHERE observed_at_ms >= ?1 AND observed_at_ms <= ?2
                 GROUP BY 1, 2
                 ORDER BY 1, 2",
            )
            .map_err(|source| sqlite_error("prepare usage load buckets", source))?;
        let rows = statement
            .query_map(params![cutoff_ms, now_ms, buckets], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    u64_from_i64_sql(row.get(1)?, 1)?,
                    u64_from_i64_sql(row.get(2)?, 2)?,
                ))
            })
            .map_err(|source| sqlite_error("query usage load buckets", source))?;
        for row in rows {
            let (resource_id, bucket, loads) =
                row.map_err(|source| sqlite_error("decode usage load bucket", source))?;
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

    /// Current rendered footprints at each Resource's head digest, one per harness and scope:
    /// the largest listing and per-use estimates across that harness's Targets.
    fn attach_usage_footprints(
        &self,
        resources: &mut BTreeMap<String, ResourceEvidence>,
    ) -> Result<(), LibraryError> {
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT footprint.resource_id, footprint.harness, footprint.scope,
                        MAX(footprint.listing_tokens), MAX(footprint.listing_chars),
                        MAX(footprint.instruction_tokens)
                 FROM resource_token_footprints AS footprint
                 JOIN resource_heads AS head ON head.resource_id = footprint.resource_id
                 JOIN resource_revisions AS revision ON revision.revision_id = head.revision_id
                 WHERE revision.bundle_digest = footprint.bundle_digest
                 GROUP BY footprint.resource_id, footprint.harness, footprint.scope
                 ORDER BY footprint.resource_id, footprint.harness, footprint.scope",
            )
            .map_err(|source| sqlite_error("prepare usage footprints", source))?;
        let optional_u64 = |row: &rusqlite::Row<'_>, column| {
            row.get::<_, Option<i64>>(column)?
                .map(|value| u64_from_i64_sql(value, column))
                .transpose()
        };
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    optional_u64(row, 3)?,
                    optional_u64(row, 4)?,
                    u64_from_i64_sql(row.get(5)?, 5)?,
                ))
            })
            .map_err(|source| sqlite_error("query usage footprints", source))?;
        for row in rows {
            let (resource_id, harness, scope, listing_tokens, listing_chars, per_use_tokens) =
                row.map_err(|source| sqlite_error("decode usage footprint", source))?;
            let Some(resource) = resources.get_mut(&resource_id) else {
                continue;
            };
            resource.footprints.push(HarnessFootprint {
                harness: parse_harness(&harness)?,
                scope: parse_scope(&scope)?,
                listing_tokens,
                listing_chars,
                per_use_tokens,
            });
        }
        Ok(())
    }

    /// Where each Resource is delivered: present native sources and installed receipts, with
    /// the scope of the source or the receipt's Target. Mirrors the Library list's availability.
    /// One delivery per harness and scope; its `since_ms` is Kitling's first-seen time there,
    /// recorded from the earliest birth time among the files delivered there (a source's real
    /// path, a receipt's artifact root) and the earliest session that offered the Resource. A
    /// file that cannot be read adds nothing; with nothing recorded it is unknown.
    fn attach_usage_deliveries(
        &self,
        resources: &mut BTreeMap<String, ResourceEvidence>,
    ) -> Result<(), LibraryError> {
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT source.resource_id, source.harness, source.scope, source.real_path
                 FROM native_sources AS source
                 WHERE source.status != 'missing'
                 UNION
                 SELECT installation.resource_id, installation.harness, installation.scope,
                        installation.artifact_root
                 FROM installations AS installation
                 WHERE installation.status NOT IN ('missing', 'not-installed')
                 ORDER BY 1, 2, 3",
            )
            .map_err(|source| sqlite_error("prepare usage deliveries", source))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .map_err(|source| sqlite_error("query usage deliveries", source))?;
        for row in rows {
            let (Some(resource_id), Some(harness), Some(scope), path) =
                row.map_err(|source| sqlite_error("decode usage delivery", source))?
            else {
                continue;
            };
            let Some(resource) = resources.get_mut(&resource_id) else {
                continue;
            };
            let harness = parse_harness(&harness)?;
            let scope = parse_scope(&scope)?;
            let since_ms = path.as_deref().and_then(file_birth_ms);
            // Rows arrive ordered by Resource, harness and scope, so a group is adjacent.
            match resource
                .deliveries
                .last_mut()
                .filter(|delivery| delivery.harness == harness && delivery.scope == scope)
            {
                Some(delivery) => {
                    delivery.since_ms = match (delivery.since_ms, since_ms) {
                        (Some(known), Some(other)) => Some(known.min(other)),
                        (known, other) => known.or(other),
                    };
                }
                None => resource.deliveries.push(ResourceDelivery {
                    harness,
                    scope,
                    since_ms,
                }),
            }
        }
        let births = resources
            .values()
            .flat_map(|resource| {
                resource.deliveries.iter().filter_map(|delivery| {
                    Some((
                        resource.resource_id.as_str(),
                        delivery.harness,
                        delivery.scope,
                        delivery.since_ms?,
                    ))
                })
            })
            .collect::<Vec<_>>();
        self.record_usage_first_seen(&births)?;
        let first_seen = self.all_usage_first_seen()?;
        for resource in resources.values_mut() {
            let seen = first_seen.get(resource.resource_id.as_str());
            for delivery in &mut resource.deliveries {
                delivery.since_ms = seen.and_then(|seen| {
                    seen.iter()
                        .find(|(harness, scope, _)| {
                            *harness == delivery.harness && *scope == delivery.scope
                        })
                        .map(|(_, _, first_seen_ms)| *first_seen_ms)
                });
            }
        }
        Ok(())
    }

    /// Every recorded first-seen time, by Resource id.
    fn all_usage_first_seen(&self) -> Result<FirstSeenTimes, LibraryError> {
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT resource_id, harness, scope, first_seen_ms FROM usage_first_seen",
            )
            .map_err(|source| sqlite_error("prepare first-seen times", source))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(|source| sqlite_error("read first-seen times", source))?;
        let mut first_seen = FirstSeenTimes::new();
        for row in rows {
            let (resource_id, harness, scope, first_seen_ms) =
                row.map_err(|source| sqlite_error("decode first-seen time", source))?;
            first_seen.entry(resource_id).or_default().push((
                parse_harness(&harness)?,
                parse_scope(&scope)?,
                first_seen_ms,
            ));
        }
        Ok(first_seen)
    }
}

/// Recorded first-seen times by Resource id: harness, scope and time.
type FirstSeenTimes = HashMap<String, Vec<(HarnessId, Scope, i64)>>;

impl LibraryStore {
    /// Records when Kitling first saw each Resource in a harness: from `births` (Resource,
    /// harness, scope, file birth time), and at user scope from the earliest recorded session
    /// that offered it there. A time only ever moves earlier, so a file Kitling rewrites or
    /// moves never makes a Resource new again. Machine-local and kept by Clear history. All of
    /// it is one write transaction.
    fn record_usage_first_seen(
        &self,
        births: &[(&str, HarnessId, Scope, i64)],
    ) -> Result<(), LibraryError> {
        let transaction =
            Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)
                .map_err(|source| sqlite_error("begin first-seen times", source))?;
        {
            let mut statement = transaction
                .prepare_cached(
                    "INSERT INTO usage_first_seen (resource_id, harness, scope, first_seen_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (resource_id, harness, scope) DO UPDATE
                     SET first_seen_ms = MIN(first_seen_ms, excluded.first_seen_ms)",
                )
                .map_err(|source| sqlite_error("prepare first-seen times", source))?;
            for (resource_id, harness, scope, born_ms) in births {
                statement
                    .execute(params![
                        resource_id,
                        harness.wire_value(),
                        scope.wire_value(),
                        (*born_ms).max(0),
                    ])
                    .map_err(|source| sqlite_error("record first-seen time", source))?;
            }
        }
        transaction
            .execute(
                "INSERT INTO usage_first_seen (resource_id, harness, scope, first_seen_ms)
                 SELECT offer.resource_id, session.harness, ?1, MIN(session.started_at_ms)
                 FROM usage_session_offers AS offer
                 JOIN usage_sessions AS session ON session.session_key = offer.session_key
                 WHERE true
                 GROUP BY offer.resource_id, session.harness
                 ON CONFLICT (resource_id, harness, scope) DO UPDATE
                 SET first_seen_ms = MIN(first_seen_ms, excluded.first_seen_ms)",
                params![Scope::User.wire_value()],
            )
            .map_err(|source| sqlite_error("record first-seen times from offers", source))?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit first-seen times", source))
    }

    /// When Kitling first saw `resource_id` in `harness` at `scope`, if it has.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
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
            .map_err(|source| sqlite_error("read first-seen time", source))
    }

    /// Per Resource and harness, the sessions in the window that offered it, and the sessions
    /// in the window that started at or after Kitling first saw it there at user scope.
    fn attach_usage_availability(
        &self,
        resources: &mut BTreeMap<String, ResourceEvidence>,
        window: ActivityWindow,
        now_ms: i64,
    ) -> Result<(), LibraryError> {
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT resource_id, harness, SUM(offered), SUM(exposed), SUM(seen)
                 FROM (
                     SELECT offer.resource_id AS resource_id, session.harness AS harness,
                            COUNT(*) AS offered, 0 AS exposed, 0 AS seen
                     FROM usage_session_offers AS offer
                     JOIN usage_sessions AS session ON session.session_key = offer.session_key
                     WHERE (?1 IS NULL OR session.started_at_ms >= ?1)
                       AND session.started_at_ms <= ?2
                     GROUP BY offer.resource_id, session.harness
                     UNION ALL
                     SELECT seen.resource_id, seen.harness, 0,
                            (SELECT COUNT(*) FROM usage_sessions AS session
                             WHERE session.harness = seen.harness
                               AND session.started_at_ms
                                   >= MAX(seen.first_seen_ms, COALESCE(?1, seen.first_seen_ms))
                               AND session.started_at_ms <= ?2),
                            1
                     FROM usage_first_seen AS seen
                     WHERE seen.scope = ?3
                 )
                 GROUP BY resource_id, harness
                 ORDER BY resource_id, harness",
            )
            .map_err(|source| sqlite_error("prepare usage availability", source))?;
        let rows = statement
            .query_map(
                params![window.cutoff_ms(now_ms), now_ms, Scope::User.wire_value()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        u64_from_i64_sql(row.get(2)?, 2)?,
                        u64_from_i64_sql(row.get(3)?, 3)?,
                        row.get::<_, i64>(4)? > 0,
                    ))
                },
            )
            .map_err(|source| sqlite_error("query usage availability", source))?;
        for row in rows {
            let (resource_id, harness, offered_sessions, exposed, seen) =
                row.map_err(|source| sqlite_error("decode usage availability", source))?;
            let Some(resource) = resources.get_mut(&resource_id) else {
                continue;
            };
            resource.availability.push(HarnessAvailability {
                harness: parse_harness(&harness)?,
                offered_sessions,
                exposed_sessions: seen.then_some(exposed),
            });
        }
        Ok(())
    }
}

/// Epoch milliseconds `path` was created, when the file exists and the platform records it.
fn file_birth_ms(path: &str) -> Option<i64> {
    let created = std::fs::metadata(path).ok()?.created().ok()?;
    let since_epoch = created.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since_epoch.as_millis()).ok()
}

fn parse_harness(harness: &str) -> Result<HarnessId, LibraryError> {
    HarnessId::parse(harness)
        .map_err(|_| LibraryError::Invalid(format!("indexed harness {harness} is invalid")))
}

fn parse_scope(scope: &str) -> Result<Scope, LibraryError> {
    Scope::from_wire(scope)
        .ok_or_else(|| LibraryError::Invalid(format!("indexed scope {scope} is invalid")))
}
