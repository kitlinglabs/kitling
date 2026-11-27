//! Upstream sources, their members, and machine-local update checks.
//!
//! `upstream_sources` and `upstream_members` are portable Library data (kind, URL, path,
//! reference, pin, and which Resource follows which folder) kept outside the authority value.
//! They are written only inside the authoring transaction that installs or resolves a source
//! ([`UpstreamRowsChange`], applied by the authority publication), together with the canonical
//! bytes and baseline capsules, so a crash leaves all of them or none. `upstream_checks` is
//! machine-local: never authority, export, or sync.

use super::timestamps::timestamp_ms;
use super::{LibraryError, LibraryStore, sqlite_error};
use domain::{
    content_proposal::ProposedChange,
    identifiers::{BundleDigest, ResourceId, UpstreamSourceId},
    trust::FileApproval,
    upstream::{
        CommitId, UpstreamMember, UpstreamPath, UpstreamPin, UpstreamSource, UpstreamSourceKind,
        validate_members,
    },
};
use engine::upstream::{FollowState, MemberCopy, PauseReason, WaitingBecause};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use std::collections::BTreeSet;

mod new_members;

/// One member row: the Resource, its folder, the digest of its baseline at the pin, and how it
/// takes the source's updates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamMemberRow {
    pub resource_id: ResourceId,
    pub upstream_path: Option<UpstreamPath>,
    /// Bundle digest of the member's files at the pin, which names its baseline capsule.
    pub baseline_digest: BundleDigest,
    pub follow: MemberFollow,
}

/// How one member takes its source's updates.
///
/// It is kept in `upstream_member_updates` beside its row (no row there: it follows them, with
/// nothing kept back). It goes with the member row, so a
/// Resource that stops following, or switches source, starts over.
///
/// It is Library data like the member row, written in the same transaction as the content it is
/// about (a restore pauses in the restore's own transaction), because it decides what an update
/// writes into the Library: a pause kept on one machine only would let another machine's update
/// overwrite the version the user went back to.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MemberFollow {
    /// Why its updates are paused, if they are.
    pub(crate) paused: Option<PauseReason>,
    /// The baseline digest of an update it did not take (it kept its copy): the update waits to
    /// be used while the baseline is still this one.
    pub(crate) held_digest: Option<BundleDigest>,
    /// The Library copy's bundle digest when the user resumed its updates: a copy still at it is
    /// not the user's edit, so the next update replaces it.
    pub(crate) resumed_digest: Option<BundleDigest>,
}

impl MemberFollow {
    /// What an update does to the member's copy, from this state, whether the copy differs from
    /// the baseline (`locally_modified`), and the copy's bundle digest.
    #[must_use]
    pub fn copy(&self, locally_modified: bool, bundle_digest: &str) -> MemberCopy {
        match self.paused {
            Some(reason) => MemberCopy::Paused(reason),
            None if !locally_modified => MemberCopy::Source,
            None if self
                .resumed_digest
                .as_ref()
                .is_some_and(|resumed| resumed.as_str() == bundle_digest) =>
            {
                MemberCopy::Resumed
            }
            None => MemberCopy::Edited,
        }
    }

    /// How the app shows it, for a member at `baseline_digest` whose copy differs from that
    /// baseline (`locally_modified`). A kept update shows only while the copy still differs from
    /// the baseline it was kept at.
    #[must_use]
    pub fn state(
        &self,
        baseline_digest: &BundleDigest,
        locally_modified: Option<bool>,
    ) -> FollowState {
        let waiting =
            locally_modified != Some(false) && self.held_digest.as_ref() == Some(baseline_digest);
        match (self.paused, waiting) {
            (Some(reason), true) => FollowState::UpdateWaiting(WaitingBecause::Paused(reason)),
            (Some(reason), false) => FollowState::Paused(reason),
            (None, true) => FollowState::UpdateWaiting(WaitingBecause::Edited),
            (None, false) => FollowState::Following,
        }
    }
}

/// A stored source with its member rows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredUpstreamSource {
    pub id: UpstreamSourceId,
    pub kind: UpstreamSourceKind,
    pub pin: UpstreamPin,
    pub members: Vec<UpstreamMemberRow>,
}

fn domain_members(members: &[UpstreamMemberRow]) -> Vec<UpstreamMember> {
    members
        .iter()
        .map(|member| UpstreamMember {
            resource_id: member.resource_id.clone(),
            upstream_path: member.upstream_path.clone(),
        })
        .collect()
}

impl StoredUpstreamSource {
    /// The source as the domain names it.
    #[must_use]
    pub fn source(&self) -> UpstreamSource {
        UpstreamSource {
            id: self.id.clone(),
            kind: self.kind.clone(),
            pin: self.pin.clone(),
            members: domain_members(&self.members),
        }
    }

    /// The member row of `resource_id`.
    #[must_use]
    pub fn member(&self, resource_id: &str) -> Option<&UpstreamMemberRow> {
        self.members
            .iter()
            .find(|member| member.resource_id.as_str() == resource_id)
    }
}

/// How a change moves the source row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UpstreamPinChange {
    /// A new source of `kind`; its members join it. `request_id` names the `source` proposal
    /// the install answers, which must propose this source and is consumed with it. `replaces`
    /// names the sources of this plugin found moved to another repository, which go in the
    /// same transaction (their Resources stay). `switches` names the members a Replace takes
    /// from the source they followed: they leave it first, and a source left with no member
    /// goes.
    Insert {
        kind: UpstreamSourceKind,
        added_at: String,
        request_id: Option<String>,
        replaces: Vec<String>,
        switches: Vec<ResourceId>,
    },
    /// The source moves from `expected` (the pin the review read) to the new pin; its members'
    /// baselines move with it. `repoint` is the source's new kind when Change source folder
    /// moved it to another folder of the same repository and reference.
    Move {
        expected: UpstreamPin,
        repoint: Option<UpstreamSourceKind>,
    },
    /// The source stays at `expected`; only how the listed members take its updates changes.
    /// Each must still be a member at its stored baseline.
    Stay { expected: UpstreamPin },
    /// The source stays at `expected` and the listed members join it (Add on a new member):
    /// their folders become known, and are no longer offered as new.
    Join { expected: UpstreamPin },
}

/// The source rows one install or resolve writes, in the authority publication transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UpstreamRowsChange {
    pub(crate) source_id: UpstreamSourceId,
    pub(crate) pin: UpstreamPin,
    pub(crate) change: UpstreamPinChange,
    pub(crate) members: Vec<UpstreamMemberRow>,
    /// What the user allowed in the review, per Resource.
    pub(crate) approvals: Vec<(ResourceId, FileApproval)>,
    /// What the user declined when installing, per Resource. An update records none: its
    /// answers only leave changed files restricted, so they wait again.
    pub(crate) declines: Vec<(ResourceId, FileApproval)>,
    /// Targets the user deselected, per Resource.
    pub(crate) excluded_targets: Vec<(ResourceId, String)>,
    pub(crate) approved_at_ms: i64,
}

fn encode_path(path: Option<&UpstreamPath>) -> &str {
    path.map_or("", UpstreamPath::as_str)
}

fn decode_path(path: &str) -> Result<Option<UpstreamPath>, LibraryError> {
    if path.is_empty() {
        return Ok(None);
    }
    UpstreamPath::parse(path)
        .map(Some)
        .map_err(|error| LibraryError::Validation(Box::new(error)))
}

/// Most bytes of an update check error kept, at a character boundary.
const MAX_CHECK_ERROR_BYTES: usize = 4096;

fn bounded_error(message: &str) -> &str {
    let mut end = message.len().min(MAX_CHECK_ERROR_BYTES);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    &message[..end]
}

fn invalid(error: domain::errors::ValidationError) -> LibraryError {
    LibraryError::Validation(Box::new(error))
}

/// Refuses a member that has a native source: one baseline is in charge, so a Resource with a
/// `NativeSourceRef` cannot join a source until it is detached.
pub(crate) fn refuse_native_member(
    connection: &Connection,
    resource_id: &str,
) -> Result<(), LibraryError> {
    let native = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM native_sources WHERE resource_id = ?1)",
            params![resource_id],
            |row| row.get::<_, bool>(0),
        )
        .map_err(|source| sqlite_error("read a member's native sources", source))?;
    if native {
        return Err(LibraryError::Conflict(format!(
            "Resource {resource_id} has a copy in a harness folder; detach it before it follows \
             a source"
        )));
    }
    Ok(())
}

/// Consumes the `source` proposal `request_id`, which must propose exactly `kind`. A `trust`
/// request or a proposal of another source is never consumed here.
fn consume_source_proposal(
    connection: &Connection,
    request_id: &str,
    kind: &UpstreamSourceKind,
) -> Result<(), LibraryError> {
    let change = connection
        .query_row(
            "SELECT change_json FROM content_proposals WHERE id = ?1 AND kind = 'source'",
            params![request_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|source| sqlite_error("read the request", source))?
        .ok_or_else(|| LibraryError::Conflict("the request is no longer waiting".into()))?;
    let Ok(ProposedChange::Source(proposed)) = serde_json::from_str::<ProposedChange>(&change)
    else {
        return Err(LibraryError::Invalid("the request is not a source".into()));
    };
    if &proposed.kind() != kind {
        return Err(LibraryError::Conflict(
            "the request proposes another source".into(),
        ));
    }
    connection
        .execute(
            "DELETE FROM content_proposals WHERE id = ?1",
            params![request_id],
        )
        .map(|_| ())
        .map_err(|source| sqlite_error("consume the request", source))
}

/// The stored sources that are the same source as `kind` ([`UpstreamSourceKind::is_same_source`]),
/// each with whether its last check found it moved to another repository.
fn sources_of_kind(
    connection: &rusqlite::Connection,
    kind: &UpstreamSourceKind,
) -> Result<Vec<(String, bool)>, LibraryError> {
    let rows = connection
        .prepare(
            "SELECT s.source_id, s.kind_json, c.error_kind IS 'moved' FROM upstream_sources s
             LEFT JOIN upstream_checks c ON c.source_id = s.source_id",
        )
        .and_then(|mut statement| {
            statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, bool>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|source| sqlite_error("read upstream source kinds", source))?;
    Ok(rows
        .into_iter()
        .filter(|(_, stored, _)| {
            serde_json::from_str::<UpstreamSourceKind>(stored)
                .is_ok_and(|stored| stored.is_same_source(kind))
        })
        .map(|(source_id, _, moved)| (source_id, moved))
        .collect())
}

/// Whether a stored source is the same source as `kind`. A source whose last check found it
/// moved to another repository does not count: installing the plugin again replaces it
/// ([`moved_sources_of_kind`]).
fn source_kind_exists(
    connection: &rusqlite::Connection,
    kind: &UpstreamSourceKind,
) -> Result<bool, LibraryError> {
    Ok(sources_of_kind(connection, kind)?
        .iter()
        .any(|(_, moved)| !moved))
}

/// The sources of `kind` whose last check found them moved to another repository: installing
/// the plugin again replaces them.
fn moved_sources_of_kind(
    connection: &rusqlite::Connection,
    kind: &UpstreamSourceKind,
) -> Result<Vec<String>, LibraryError> {
    Ok(sources_of_kind(connection, kind)?
        .into_iter()
        .filter_map(|(source_id, moved)| moved.then_some(source_id))
        .collect())
}

/// Removes the moved sources of `kind` an install `replaces`, read in its transaction under the
/// Library lock: each must still be one.
fn replace_moved_sources(
    connection: &Connection,
    kind: &UpstreamSourceKind,
    replaces: &[String],
) -> Result<(), LibraryError> {
    let moved = moved_sources_of_kind(connection, kind)?;
    for source_id in replaces {
        if !moved.contains(source_id) {
            return Err(LibraryError::Conflict(
                "the source changed since it was reviewed; review it again".into(),
            ));
        }
        delete_source_rows(connection, source_id)?;
    }
    Ok(())
}

/// `switched` leave the sources they follow, each of which goes once it has no member left (its
/// check row by cascade). The Resources stay.
fn leave_followed_sources(
    connection: &Connection,
    switched: &[ResourceId],
) -> Result<(), LibraryError> {
    if switched.is_empty() {
        return Ok(());
    }
    for resource_id in switched {
        connection
            .execute(
                "DELETE FROM upstream_members WHERE resource_id = ?1",
                params![resource_id.as_str()],
            )
            .map_err(|source| sqlite_error("leave a followed source", source))?;
    }
    remove_empty_sources(connection)
}

/// Removes `source_id` and its member rows; its check row goes by cascade. Its Resources stay.
fn delete_source_rows(connection: &Connection, source_id: &str) -> Result<(), LibraryError> {
    connection
        .execute(
            "DELETE FROM upstream_members WHERE source_id = ?1",
            params![source_id],
        )
        .and_then(|_| {
            connection.execute(
                "DELETE FROM upstream_sources WHERE source_id = ?1",
                params![source_id],
            )
        })
        .map(|_| ())
        .map_err(|source| sqlite_error("remove upstream source", source))
}

/// Applies one install or resolve inside the publication transaction.
pub(crate) fn apply_upstream_change(
    transaction: &Transaction<'_>,
    change: &UpstreamRowsChange,
) -> Result<(), LibraryError> {
    validate_members(&domain_members(&change.members)).map_err(invalid)?;
    let source_id = change.source_id.as_str();
    match &change.change {
        UpstreamPinChange::Insert {
            kind,
            added_at,
            request_id,
            replaces,
            switches,
        } => {
            if let Some(request_id) = request_id {
                consume_source_proposal(transaction, request_id, kind)?;
            }
            replace_moved_sources(transaction, kind, replaces)?;
            leave_followed_sources(transaction, switches)?;
            let kind_json = serde_json::to_string(kind)
                .map_err(|error| LibraryError::Invalid(format!("encode source kind: {error}")))?;
            // Backstop for the check install makes under the Library lock: one source per kind.
            if source_kind_exists(transaction, kind)? {
                return Err(LibraryError::Conflict(format!(
                    "{} is already in the Library",
                    kind.identity()
                )));
            }
            transaction
                .execute(
                    "INSERT INTO upstream_sources
                         (source_id, kind, kind_json, pin_commit, pin_upstream_digest, added_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        source_id,
                        kind.name(),
                        kind_json,
                        change.pin.commit.as_str(),
                        change.pin.upstream_digest.as_str(),
                        timestamp_ms(added_at, "upstream source addedAt")?
                    ],
                )
                .map_err(|source| sqlite_error("record upstream source", source))?;
            insert_members(transaction, source_id, &change.members)?;
        }
        UpstreamPinChange::Join { expected } => {
            new_members::join(transaction, source_id, expected, &change.members)?;
        }
        UpstreamPinChange::Move { expected, repoint } => {
            if let Some(kind) = repoint {
                repoint_source(transaction, source_id, kind)?;
            }
            let moved = transaction
                .execute(
                    "UPDATE upstream_sources SET pin_commit = ?2, pin_upstream_digest = ?3
                     WHERE source_id = ?1 AND pin_commit = ?4 AND pin_upstream_digest = ?5",
                    params![
                        source_id,
                        change.pin.commit.as_str(),
                        change.pin.upstream_digest.as_str(),
                        expected.commit.as_str(),
                        expected.upstream_digest.as_str()
                    ],
                )
                .map_err(|source| sqlite_error("move upstream pin", source))?;
            if moved != 1 {
                return Err(LibraryError::Conflict(
                    "the source changed since it was reviewed; review it again".into(),
                ));
            }
            forget_check_members(transaction, source_id)?;
            move_baselines(transaction, source_id, &change.members)?;
        }
        UpstreamPinChange::Stay { expected } => {
            stay_at_pin(transaction, source_id, expected, &change.members)?;
        }
    }
    record_review(transaction, change)
}

/// Inserts `members` into `source_id`, each with how it takes the updates.
fn insert_members(
    transaction: &Transaction<'_>,
    source_id: &str,
    members: &[UpstreamMemberRow],
) -> Result<(), LibraryError> {
    for member in members {
        refuse_native_member(transaction, member.resource_id.as_str())?;
        transaction
            .execute(
                "INSERT INTO upstream_members
                     (resource_id, source_id, upstream_path, baseline_digest)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    member.resource_id.as_str(),
                    source_id,
                    encode_path(member.upstream_path.as_ref()),
                    member.baseline_digest.as_str()
                ],
            )
            .map_err(|source| sqlite_error("record upstream member", source))?;
        write_member_follow(transaction, member)?;
    }
    Ok(())
}

/// Moves each member of `source_id` to its new baseline, with how it takes the updates now.
fn move_baselines(
    transaction: &Transaction<'_>,
    source_id: &str,
    members: &[UpstreamMemberRow],
) -> Result<(), LibraryError> {
    for member in members {
        let updated = transaction
            .execute(
                "UPDATE upstream_members SET baseline_digest = ?3
                 WHERE resource_id = ?1 AND source_id = ?2 AND upstream_path = ?4",
                params![
                    member.resource_id.as_str(),
                    source_id,
                    member.baseline_digest.as_str(),
                    encode_path(member.upstream_path.as_ref())
                ],
            )
            .map_err(|source| sqlite_error("move upstream baseline", source))?;
        if updated != 1 {
            return Err(LibraryError::Conflict(
                "a member left the source since it was reviewed; review it again".into(),
            ));
        }
        write_member_follow(transaction, member)?;
    }
    Ok(())
}

/// Writes how `members` take the updates of `source_id`, which must still be at `expected`, each
/// member at its stored baseline.
fn stay_at_pin(
    transaction: &Transaction<'_>,
    source_id: &str,
    expected: &UpstreamPin,
    members: &[UpstreamMemberRow],
) -> Result<(), LibraryError> {
    let unchanged = transaction
        .query_row(
            "SELECT 1 FROM upstream_sources
             WHERE source_id = ?1 AND pin_commit = ?2 AND pin_upstream_digest = ?3",
            params![
                source_id,
                expected.commit.as_str(),
                expected.upstream_digest.as_str()
            ],
            |_| Ok(()),
        )
        .optional()
        .map_err(|source| sqlite_error("read upstream pin", source))?
        .is_some();
    if !unchanged {
        return Err(LibraryError::Conflict(
            "the source changed; read it again".into(),
        ));
    }
    for member in members {
        let at_baseline = transaction
            .query_row(
                "SELECT 1 FROM upstream_members
                 WHERE resource_id = ?1 AND source_id = ?2 AND baseline_digest = ?3",
                params![
                    member.resource_id.as_str(),
                    source_id,
                    member.baseline_digest.as_str()
                ],
                |_| Ok(()),
            )
            .optional()
            .map_err(|source| sqlite_error("read upstream member", source))?
            .is_some();
        if !at_baseline {
            return Err(LibraryError::Conflict(
                "the Resource no longer follows the source as it was read".into(),
            ));
        }
        write_member_follow(transaction, member)?;
    }
    Ok(())
}

/// Writes how `member` takes its source's updates: a row while anything is set, none otherwise.
fn write_member_follow(
    connection: &Connection,
    member: &UpstreamMemberRow,
) -> Result<(), LibraryError> {
    let follow = &member.follow;
    connection
        .execute(
            "DELETE FROM upstream_member_updates WHERE resource_id = ?1",
            params![member.resource_id.as_str()],
        )
        .map_err(|source| sqlite_error("clear member updates", source))?;
    if follow == &MemberFollow::default() {
        return Ok(());
    }
    connection
        .execute(
            "INSERT INTO upstream_member_updates
                 (resource_id, paused, held_digest, resumed_digest)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                member.resource_id.as_str(),
                follow.paused.map(PauseReason::as_str),
                follow.held_digest.as_ref().map(BundleDigest::as_str),
                follow.resumed_digest.as_ref().map(BundleDigest::as_str)
            ],
        )
        .map(|_| ())
        .map_err(|source| sqlite_error("record member updates", source))
}

/// Forgets which members an earlier check found changed: they were changed against the old pin.
fn forget_check_members(connection: &Connection, source_id: &str) -> Result<(), LibraryError> {
    connection
        .execute(
            "DELETE FROM upstream_check_members WHERE source_id = ?1",
            params![source_id],
        )
        .map(|_| ())
        .map_err(|source| sqlite_error("forget the old pin's check members", source))
}

/// Moves a source to another folder of its repository (Change source folder): only the path of
/// a git source may change, and the new folder must not already be another source.
fn repoint_source(
    connection: &Connection,
    source_id: &str,
    kind: &UpstreamSourceKind,
) -> Result<(), LibraryError> {
    let stored = connection
        .query_row(
            "SELECT kind_json FROM upstream_sources WHERE source_id = ?1",
            params![source_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|source| sqlite_error("read upstream source kind", source))?
        .ok_or_else(|| LibraryError::NotFound(format!("source {source_id} was not found")))?;
    let stored = serde_json::from_str::<UpstreamSourceKind>(&stored)
        .map_err(|error| LibraryError::Invalid(format!("decode source {source_id}: {error}")))?;
    if !kind.is_relocation_of(&stored) {
        return Err(LibraryError::Invalid(
            "only the folder of a git source, or a plugin's place in its own repository, can \
             change"
                .into(),
        ));
    }
    // Another source may already read the new place (another folder of the repository, or a
    // plugin folder another catalog reaches): the move is refused. A source found moved counts
    // too: it holds its place until an install replaces it.
    if sources_of_kind(connection, kind)?
        .iter()
        .any(|(other, _)| other != source_id)
    {
        return Err(LibraryError::Conflict(format!(
            "{} is already in the Library",
            kind.identity()
        )));
    }
    let kind_json = serde_json::to_string(kind)
        .map_err(|error| LibraryError::Invalid(format!("encode source kind: {error}")))?;
    connection
        .execute(
            "UPDATE upstream_sources SET kind_json = ?2 WHERE source_id = ?1",
            params![source_id, kind_json],
        )
        .map_err(|source| sqlite_error("change source folder", source))?;
    // The last check was of the old folder: its error and any update it found no longer apply.
    // A pause is the user's choice about the source, so it stays.
    connection
        .execute(
            "DELETE FROM upstream_checks WHERE source_id = ?1 AND paused = 0",
            params![source_id],
        )
        .and_then(|_| {
            connection.execute(
                "UPDATE upstream_checks SET checked_at_ms = 0, last_error = NULL,
                     error_kind = NULL, available_commit = NULL, available_digest = NULL,
                     skipped_digest = NULL, notified_at_ms = NULL
                 WHERE source_id = ?1",
                params![source_id],
            )
        })
        .and_then(|_| {
            connection.execute(
                "DELETE FROM upstream_check_members WHERE source_id = ?1",
                params![source_id],
            )
        })
        .map(|_| ())
        .map_err(|source| sqlite_error("forget the old folder's check", source))
}

/// Records what the user allowed and declined and the Targets they deselected, per Resource,
/// and the name clashes the install left.
fn record_review(connection: &Connection, change: &UpstreamRowsChange) -> Result<(), LibraryError> {
    for (resource_id, approval) in &change.approvals {
        super::file_approvals::insert_file_approvals(
            connection,
            resource_id.as_str(),
            std::slice::from_ref(approval),
            change.approved_at_ms,
        )?;
    }
    for (resource_id, decline) in &change.declines {
        super::file_approvals::insert_file_declines(
            connection,
            resource_id.as_str(),
            std::slice::from_ref(decline),
            change.approved_at_ms,
        )?;
    }
    for (resource_id, target_id) in &change.excluded_targets {
        super::delivery_exclusions::insert_delivery_exclusions(
            connection,
            resource_id.as_str(),
            std::slice::from_ref(target_id),
        )?;
    }
    Ok(())
}

/// Removes every source with no members left, with its machine-local check row. Runs in the
/// transaction that deletes a Resource, after its membership cascaded away.
pub(crate) fn remove_empty_sources(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute(
            "DELETE FROM upstream_sources
             WHERE source_id NOT IN (SELECT source_id FROM upstream_members)",
            [],
        )
        .map(|_| ())
        .map_err(|source| sqlite_error("remove a source with no members", source))
}

type SourceRow = (String, String, String, String);

fn source_from_row(
    connection: &Connection,
    (source_id, kind_json, commit, digest): SourceRow,
) -> Result<StoredUpstreamSource, LibraryError> {
    let kind = serde_json::from_str::<UpstreamSourceKind>(&kind_json)
        .map_err(|error| LibraryError::Invalid(format!("decode source {source_id}: {error}")))?;
    let members = connection
        .prepare_cached(
            "SELECT members.resource_id, members.upstream_path, members.baseline_digest,
                    updates.paused, updates.held_digest, updates.resumed_digest
             FROM upstream_members AS members
             LEFT JOIN upstream_member_updates AS updates
               ON updates.resource_id = members.resource_id
             WHERE members.source_id = ?1
             ORDER BY members.upstream_path, members.resource_id",
        )
        .and_then(|mut statement| {
            statement
                .query_map(params![source_id], |row| {
                    Ok((
                        (
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ),
                        (
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, Option<String>>(5)?,
                        ),
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|source| sqlite_error("read upstream members", source))?
        .into_iter()
        .map(|((resource_id, path, digest), (paused, held, resumed))| {
            let digest_of = |value: Option<String>| {
                value
                    .map(|value| BundleDigest::try_new(value).map_err(invalid))
                    .transpose()
            };
            Ok(UpstreamMemberRow {
                resource_id: ResourceId::try_new(resource_id).map_err(invalid)?,
                upstream_path: decode_path(&path)?,
                baseline_digest: BundleDigest::try_new(digest).map_err(invalid)?,
                follow: MemberFollow {
                    paused: paused
                        .map(|paused| {
                            PauseReason::parse(&paused).ok_or_else(|| {
                                LibraryError::Invalid(format!("unknown pause reason {paused}"))
                            })
                        })
                        .transpose()?,
                    held_digest: digest_of(held)?,
                    resumed_digest: digest_of(resumed)?,
                },
            })
        })
        .collect::<Result<Vec<_>, LibraryError>>()?;
    Ok(StoredUpstreamSource {
        id: UpstreamSourceId::try_new(source_id).map_err(invalid)?,
        kind,
        pin: UpstreamPin {
            commit: CommitId::parse(&commit).map_err(invalid)?,
            upstream_digest: BundleDigest::try_new(digest).map_err(invalid)?,
        },
        members,
    })
}

impl LibraryStore {
    /// The sources, oldest first, at most `limit`.
    ///
    /// # Errors
    ///
    /// Returns a storage or decoding error.
    pub fn upstream_sources(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<StoredUpstreamSource>, LibraryError> {
        let rows = self
            .connection
            .prepare(
                "SELECT source_id, kind_json, pin_commit, pin_upstream_digest
                 FROM upstream_sources ORDER BY added_at_ms, source_id LIMIT ?1 OFFSET ?2",
            )
            .and_then(|mut statement| {
                statement
                    .query_map(
                        params![
                            i64::try_from(limit).unwrap_or(i64::MAX),
                            i64::try_from(offset).unwrap_or(i64::MAX)
                        ],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )?
                    .collect::<Result<Vec<SourceRow>, _>>()
            })
            .map_err(|source| sqlite_error("read upstream sources", source))?;
        rows.into_iter()
            .map(|row| source_from_row(&self.connection, row))
            .collect()
    }

    /// Whether a source that is the same source as `kind` exists, not counting one found
    /// moved to another repository.
    ///
    /// # Errors
    ///
    /// Returns a read or encoding failure.
    pub fn has_upstream_source_of_kind(
        &self,
        kind: &UpstreamSourceKind,
    ) -> Result<bool, LibraryError> {
        source_kind_exists(&self.connection, kind)
    }

    /// The sources of `kind` found moved to another repository, which installing it again
    /// replaces, each with its members.
    ///
    /// # Errors
    ///
    /// Returns a read or encoding failure.
    pub fn moved_upstream_sources_of_kind(
        &self,
        kind: &UpstreamSourceKind,
    ) -> Result<Vec<(String, BTreeSet<String>)>, LibraryError> {
        moved_sources_of_kind(&self.connection, kind)?
            .into_iter()
            .map(|source_id| {
                let members = self
                    .connection
                    .prepare_cached("SELECT resource_id FROM upstream_members WHERE source_id = ?1")
                    .and_then(|mut statement| {
                        statement
                            .query_map(params![source_id], |row| row.get::<_, String>(0))?
                            .collect::<Result<BTreeSet<_>, _>>()
                    })
                    .map_err(|source| sqlite_error("read upstream members", source))?;
                Ok((source_id, members))
            })
            .collect()
    }

    /// One source, or `None` when there is none with that id.
    ///
    /// # Errors
    ///
    /// Returns a storage or decoding error.
    pub fn upstream_source(
        &self,
        source_id: &str,
    ) -> Result<Option<StoredUpstreamSource>, LibraryError> {
        let row = self
            .connection
            .query_row(
                "SELECT source_id, kind_json, pin_commit, pin_upstream_digest
                 FROM upstream_sources WHERE source_id = ?1",
                params![source_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(|source| sqlite_error("read upstream source", source))?;
        row.map(|row| source_from_row(&self.connection, row))
            .transpose()
    }

    /// The source `resource_id` follows, with every member row, or `None` when it follows none.
    ///
    /// # Errors
    ///
    /// Returns a storage or decoding error.
    pub(crate) fn upstream_source_of(
        &self,
        resource_id: &str,
    ) -> Result<Option<StoredUpstreamSource>, LibraryError> {
        let source_id = self
            .connection
            .query_row(
                "SELECT source_id FROM upstream_members WHERE resource_id = ?1",
                params![resource_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|source| sqlite_error("read upstream member", source))?;
        source_id.map_or_else(|| Ok(None), |source_id| self.upstream_source(&source_id))
    }

    /// The kind of the source `resource_id` follows and the member's path in it, or `None`
    /// when it follows none: one indexed row, without the source's other members.
    ///
    /// # Errors
    ///
    /// Returns a storage or decoding error.
    pub fn upstream_membership(
        &self,
        resource_id: &str,
    ) -> Result<Option<(UpstreamSourceKind, Option<UpstreamPath>)>, LibraryError> {
        let row = self
            .connection
            .prepare_cached(
                "SELECT sources.kind_json, members.upstream_path
                 FROM upstream_members AS members
                 JOIN upstream_sources AS sources ON sources.source_id = members.source_id
                 WHERE members.resource_id = ?1",
            )
            .and_then(|mut statement| {
                statement
                    .query_row(params![resource_id], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .optional()
            })
            .map_err(|source| sqlite_error("read upstream member", source))?;
        row.map(|(kind_json, path)| {
            let kind = serde_json::from_str::<UpstreamSourceKind>(&kind_json).map_err(|error| {
                LibraryError::Invalid(format!("decode source of {resource_id}: {error}"))
            })?;
            Ok((kind, decode_path(&path)?))
        })
        .transpose()
    }

    /// A member Resource (its name, description, kind and manifest), from its metadata alone
    /// (no bytes are read).
    ///
    /// # Errors
    ///
    /// Returns a storage or decoding error.
    pub fn resource_summary_for_upstream(
        &self,
        resource_id: &str,
    ) -> Result<Option<domain::resource::Resource>, LibraryError> {
        super::resource_authority::read_resource_metadata(self, resource_id)
    }

    /// Every Skill of the Library as `(id, name, slug)`, in name order, from the index alone:
    /// what Discover matches its entries against. A Skill whose indexed metadata holds no slug
    /// takes its name's.
    ///
    /// # Errors
    ///
    /// Returns a storage or decoding error.
    pub fn library_skills(&self) -> Result<Vec<engine::upstream::LibrarySkill>, LibraryError> {
        let rows = self
            .connection
            .prepare(
                "SELECT id, name, json_extract(payload_json, '$.slug') FROM resources
                 WHERE kind = 'skill'
                 ORDER BY name COLLATE NOCASE, id",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<String>>(2)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read library skills", source))?;
        rows.into_iter()
            .map(|(id, name, slug)| {
                Ok(engine::upstream::LibrarySkill {
                    resource_id: ResourceId::try_new(id).map_err(invalid)?,
                    slug: slug
                        .unwrap_or_else(|| domain::resource::slugify(&name).as_str().to_owned()),
                    name,
                })
            })
            .collect()
    }

    /// Every Resource that follows a source.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub fn upstream_member_ids(&self) -> Result<BTreeSet<String>, LibraryError> {
        self.connection
            .prepare("SELECT resource_id FROM upstream_members")
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<Result<BTreeSet<_>, _>>()
            })
            .map_err(|source| sqlite_error("read upstream members", source))
    }

    /// Every member's `(source, resource, baseline digest)`, which name the baseline capsules
    /// to keep.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub(crate) fn upstream_baselines(&self) -> Result<Vec<(String, String, String)>, LibraryError> {
        self.connection
            .prepare("SELECT source_id, resource_id, baseline_digest FROM upstream_members")
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read upstream baselines", source))
    }

    /// Applies a change that touches no file (a pin moved by files outside every member
    /// folder) in its own transaction.
    ///
    /// # Errors
    ///
    /// Returns a conflict when the source moved since the review, and a storage error otherwise.
    pub(crate) fn apply_upstream_rows(
        &mut self,
        change: &UpstreamRowsChange,
    ) -> Result<(), LibraryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin upstream change", source))?;
        apply_upstream_change(&transaction, change)?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit upstream change", source))
    }

    /// Removes `source_id`: every member row, the source, and (by cascade) its machine-local
    /// check row, in one transaction. The Resources and their revisions stay. Returns the
    /// former members, or `None` when no such source exists.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub(crate) fn remove_upstream_source(
        &mut self,
        source_id: &str,
    ) -> Result<Option<Vec<ResourceId>>, LibraryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin remove source", source))?;
        let exists = transaction
            .query_row(
                "SELECT 1 FROM upstream_sources WHERE source_id = ?1",
                params![source_id],
                |_| Ok(()),
            )
            .optional()
            .map_err(|source| sqlite_error("read upstream source", source))?
            .is_some();
        if !exists {
            return Ok(None);
        }
        let members = {
            let mut statement = transaction
                .prepare(
                    "SELECT resource_id FROM upstream_members WHERE source_id = ?1
                     ORDER BY resource_id",
                )
                .map_err(|source| sqlite_error("read upstream members", source))?;
            statement
                .query_map(params![source_id], |row| row.get::<_, String>(0))
                .and_then(Iterator::collect::<Result<Vec<_>, _>>)
                .map_err(|source| sqlite_error("read upstream members", source))?
        };
        transaction
            .execute(
                "DELETE FROM upstream_members WHERE source_id = ?1",
                params![source_id],
            )
            .map_err(|source| sqlite_error("remove upstream members", source))?;
        transaction
            .execute(
                "DELETE FROM upstream_sources WHERE source_id = ?1",
                params![source_id],
            )
            .map_err(|source| sqlite_error("remove upstream source", source))?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit remove source", source))?;
        members
            .into_iter()
            .map(ResourceId::try_new)
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
            .map_err(invalid)
    }

    /// Stops `resource_id` following its source: its member row goes, and the source with its
    /// last member. The Resource and its revisions stay. Returns whether it followed one.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub(crate) fn stop_upstream_updates(
        &mut self,
        resource_id: &str,
    ) -> Result<bool, LibraryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin stop updates", source))?;
        let removed = transaction
            .execute(
                "DELETE FROM upstream_members WHERE resource_id = ?1",
                params![resource_id],
            )
            .map_err(|source| sqlite_error("remove upstream member", source))?;
        remove_empty_sources(&transaction)?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit stop updates", source))?;
        Ok(removed == 1)
    }

    /// Records one update check, a skipped update, or a notification: machine-local, outside
    /// authority, so it never touches the authority digest, publishes a revision, or wakes
    /// reconciliation. A failure's message must already be sanitised
    /// (`domain::trust::remote_text`); it is bounded again here.
    ///
    /// A check that found nothing new forgets the pin an earlier check found; a failed check
    /// keeps it, so an update found before going offline can still be reviewed. A check of a
    /// source whose pin, folder, or kind changed since it started is dropped, and so is a check
    /// of a source removed since it started (a pass checking every source carries on).
    ///
    /// # Errors
    ///
    /// Returns a storage error, or a not-found error for any other write to an unknown source.
    pub fn record_update_check(
        &self,
        source_id: &str,
        write: &engine::upstream::UpdateCheckWrite,
    ) -> Result<(), LibraryError> {
        use engine::upstream::UpdateCheckWrite;
        // The pin comparison and the writes share one write transaction, so a pin that moves
        // while the check is recorded cannot receive what was found at the old one.
        let transaction =
            Transaction::new_unchecked(&self.connection, rusqlite::TransactionBehavior::Immediate)
                .map_err(|source| sqlite_error("record update check", source))?;
        let stored = transaction
            .query_row(
                "SELECT kind_json, pin_commit, pin_upstream_digest FROM upstream_sources
                 WHERE source_id = ?1",
                params![source_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|source| sqlite_error("read upstream source", source))?;
        let Some(stored) = stored else {
            if matches!(write, UpdateCheckWrite::Checked { .. }) {
                // The source was removed while the check ran: there is nothing to record.
                return Ok(());
            }
            return Err(LibraryError::NotFound(format!(
                "source {source_id} was not found"
            )));
        };
        if let UpdateCheckWrite::Checked { base_pin, kind, .. } = write {
            let unchanged = serde_json::from_str::<UpstreamSourceKind>(&stored.0)
                .is_ok_and(|stored_kind| stored_kind == *kind)
                && stored.1 == base_pin.commit.as_str()
                && stored.2 == base_pin.upstream_digest.as_str();
            if !unchanged {
                // The source moved its pin, folder, or kind while the check ran: what it found
                // was about another source state, so it is dropped.
                return Ok(());
            }
        }
        match write {
            UpdateCheckWrite::Checked {
                checked_at_ms,
                outcome: Ok(found),
                ..
            } => Self::write_found_update(&transaction, source_id, *checked_at_ms, found.as_ref()),
            UpdateCheckWrite::Checked {
                checked_at_ms,
                outcome: Err(failure),
                ..
            } => Self::write_failed_check(&transaction, source_id, *checked_at_ms, failure),
            UpdateCheckWrite::Notified { at_ms } => transaction
                .execute(
                    "INSERT INTO upstream_checks (source_id, checked_at_ms, notified_at_ms)
                     VALUES (?1, 0, ?2)
                     ON CONFLICT(source_id) DO UPDATE SET notified_at_ms = excluded.notified_at_ms",
                    params![source_id, (*at_ms).max(0)],
                )
                .map(|_| ()),
            UpdateCheckWrite::Paused { paused } => transaction
                .execute(
                    "INSERT INTO upstream_checks (source_id, checked_at_ms, paused)
                     VALUES (?1, 0, ?2)
                     ON CONFLICT(source_id) DO UPDATE SET paused = excluded.paused",
                    params![source_id, i64::from(*paused)],
                )
                .map(|_| ()),
            UpdateCheckWrite::SkipNewMembers { paths }
            | UpdateCheckWrite::FoldersAtPin { paths } => {
                new_members::mark_known(&transaction, source_id, paths)
            }
        }
        .and_then(|()| transaction.commit())
        .map_err(|source| sqlite_error("record update check", source))
    }

    /// Records a failed check: an offline one keeps the time of the last check that reached the
    /// source; any other records its time.
    ///
    /// A move found before survives an offline, folder-missing, or unavailable check, which did
    /// not reach the catalog: only a check that does (finding the plugin back, or another move)
    /// replaces it. A move also forgets any update found before (one found before came from
    /// where the plugin no longer is).
    fn write_failed_check(
        connection: &Connection,
        source_id: &str,
        checked_at_ms: i64,
        failure: &engine::upstream::UpdateCheckFailure,
    ) -> rusqlite::Result<()> {
        use engine::upstream::UpdateCheckErrorKind;
        match failure.kind {
            // An offline check learned nothing about the source: the time stays that of the
            // last check that reached it (none yet: 0).
            UpdateCheckErrorKind::Offline => connection.execute(
                "INSERT INTO upstream_checks (source_id, checked_at_ms, last_error, error_kind)
                 VALUES (?1, 0, ?2, ?3)
                 ON CONFLICT(source_id) DO UPDATE SET
                     last_error = excluded.last_error,
                     error_kind = excluded.error_kind
                 WHERE upstream_checks.error_kind IS NOT 'moved'",
                params![
                    source_id,
                    bounded_error(&failure.message),
                    failure.kind.as_str()
                ],
            )?,
            UpdateCheckErrorKind::Moved => {
                connection.execute(
                    "INSERT INTO upstream_checks (source_id, checked_at_ms, last_error, error_kind)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(source_id) DO UPDATE SET
                         checked_at_ms = excluded.checked_at_ms,
                         last_error = excluded.last_error,
                         error_kind = excluded.error_kind,
                         available_commit = NULL,
                         available_digest = NULL",
                    params![
                        source_id,
                        checked_at_ms.max(0),
                        bounded_error(&failure.message),
                        failure.kind.as_str()
                    ],
                )?;
                connection.execute(
                    "DELETE FROM upstream_check_members WHERE source_id = ?1",
                    params![source_id],
                )?
            }
            UpdateCheckErrorKind::FolderMissing | UpdateCheckErrorKind::Unavailable => connection
                .execute(
                "INSERT INTO upstream_checks (source_id, checked_at_ms, last_error, error_kind)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(source_id) DO UPDATE SET
                         checked_at_ms = excluded.checked_at_ms,
                         last_error = excluded.last_error,
                         error_kind = excluded.error_kind
                     WHERE upstream_checks.error_kind IS NOT 'moved'",
                params![
                    source_id,
                    checked_at_ms.max(0),
                    bounded_error(&failure.message),
                    failure.kind.as_str()
                ],
            )?,
        };
        Ok(())
    }

    fn write_found_update(
        transaction: &Transaction<'_>,
        source_id: &str,
        checked_at_ms: i64,
        found: Option<&engine::upstream::FoundUpdate>,
    ) -> rusqlite::Result<()> {
        transaction.execute(
            "INSERT INTO upstream_checks
                 (source_id, checked_at_ms, last_error, error_kind, available_commit,
                  available_digest)
             VALUES (?1, ?2, NULL, NULL, ?3, ?4)
             ON CONFLICT(source_id) DO UPDATE SET
                 checked_at_ms = excluded.checked_at_ms,
                 last_error = NULL,
                 error_kind = NULL,
                 available_commit = excluded.available_commit,
                 available_digest = excluded.available_digest",
            params![
                source_id,
                checked_at_ms.max(0),
                found.map(|found| found.pin.commit.as_str()),
                found.map(|found| found.pin.upstream_digest.as_str())
            ],
        )?;
        transaction.execute(
            "DELETE FROM upstream_check_members WHERE source_id = ?1",
            params![source_id],
        )?;
        for resource_id in found.map_or(&[][..], |found| found.changed_members.as_slice()) {
            // Only a member that still follows this source can be offered the update.
            transaction.execute(
                "INSERT OR IGNORE INTO upstream_check_members (source_id, resource_id)
                 SELECT ?1, resource_id FROM upstream_members
                 WHERE resource_id = ?2 AND source_id = ?1",
                params![source_id, resource_id.as_str()],
            )?;
        }
        new_members::write_found(
            transaction,
            source_id,
            found.map_or(&[][..], |found| found.new_members.as_slice()),
        )
    }

    /// The last update check of a source.
    ///
    /// # Errors
    ///
    /// Returns a storage or decoding error.
    pub fn upstream_check(
        &self,
        source_id: &str,
    ) -> Result<Option<engine::upstream::UpstreamCheck>, LibraryError> {
        let row = self
            .connection
            .query_row(
                "SELECT checked_at_ms, last_error, error_kind, available_commit, available_digest,
                        notified_at_ms, paused
                 FROM upstream_checks WHERE source_id = ?1",
                params![source_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<i64>>(5)?,
                        row.get::<_, i64>(6)? != 0,
                    ))
                },
            )
            .optional()
            .map_err(|source| sqlite_error("read update check", source))?;
        let Some((checked_at_ms, last_error, error_kind, commit, digest, notified, paused)) = row
        else {
            return Ok(None);
        };
        let available = match (commit, digest) {
            (Some(commit), Some(digest)) => Some(UpstreamPin {
                commit: CommitId::parse(&commit).map_err(invalid)?,
                upstream_digest: BundleDigest::try_new(digest).map_err(invalid)?,
            }),
            _ => None,
        };
        let changed_members = {
            let mut statement = self
                .connection
                .prepare(
                    "SELECT resource_id FROM upstream_check_members
                     WHERE source_id = ?1 ORDER BY resource_id",
                )
                .map_err(|source| sqlite_error("read update check members", source))?;
            let ids = statement
                .query_map(params![source_id], |row| row.get::<_, String>(0))
                .and_then(Iterator::collect::<Result<Vec<_>, _>>)
                .map_err(|source| sqlite_error("read update check members", source))?;
            ids.into_iter()
                .map(ResourceId::try_new)
                .collect::<Result<Vec<_>, _>>()
                .map_err(invalid)?
        };
        let new_members = new_members::offered(&self.connection, source_id)?;
        Ok(Some(engine::upstream::UpstreamCheck {
            checked_at_ms,
            changed_members,
            new_members,
            last_error,
            error_kind: error_kind
                .as_deref()
                .and_then(engine::upstream::UpdateCheckErrorKind::parse),
            available,
            notified_at_ms: notified,
            paused,
        }))
    }
}
