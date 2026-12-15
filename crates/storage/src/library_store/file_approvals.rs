//! Machine-local file approvals and declines: `(resource, path, file_digest, kind)` rows in
//! `workspace.db`.
//!
//! A decline is the user's Don't allow: the file stays restricted, as without an approval, but
//! it stops waiting until its digest changes. A file is approved or declined at one digest, never
//! both: recording either removes the other.
//!
//! These rows are outside the authority value, so they never reach the authority digest, a
//! revision, a portable export, or a sync payload. Delivery reads them through
//! [`LibraryStore::delivery_resource_with_files`]: one indexed query, only for a Resource with an
//! executable or a capability field (`harnesses::file_approvals`).

use super::SqliteResultExt as _;
use super::{LibraryError, LibraryStore};
use domain::{
    resource::Resource,
    trust::{ApprovalKind, ApprovedFiles, FileApproval},
};
use engine::ports::DeliveryRules;
use engine::{
    canonical_bundle::CanonicalBundle,
    install_preview::{InstallDecision, WaitingApprovals, WaitingResource},
    target_application::DeliveryBundle,
};
use rusqlite::{Connection, params};

const MAX_APPROVALS_PER_GRANT: usize = 4_096;

#[must_use]
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl LibraryStore {
    pub fn file_approvals(&self, resource_id: &str) -> Result<ApprovedFiles, LibraryError> {
        Ok(self
            .file_decisions(Decision::Allowed, resource_id)?
            .into_iter()
            .collect())
    }

    pub fn file_declines(&self, resource_id: &str) -> Result<Vec<FileApproval>, LibraryError> {
        let mut declines = self.file_decisions(Decision::Declined, resource_id)?;
        declines.sort();
        Ok(declines)
    }

    fn file_decisions(
        &self,
        decision: Decision,
        resource_id: &str,
    ) -> Result<Vec<FileApproval>, LibraryError> {
        let rows = super::query_vec(
            &self.connection,
            &format!(
                "SELECT path, file_digest, kind FROM {} WHERE resource_id = ?1",
                decision.table()
            ),
            params![resource_id],
            "read file decisions",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?;
        rows.into_iter()
            .map(|(path, digest, kind)| {
                let kind = ApprovalKind::parse(&kind).ok_or_else(|| {
                    LibraryError::Invalid(format!("file decision kind {kind} is unknown"))
                })?;
                Ok(FileApproval { path, digest, kind })
            })
            .collect()
    }

    /// One Resource as harnesses receive it, read with its approvals only when its delivery
    /// depends on them.
    pub fn delivery_resource_with_files(
        &self,
        rules: &dyn DeliveryRules,
        resource_id: &str,
    ) -> Result<Option<DeliveryBundle>, LibraryError> {
        let Some((resource, bundle)) = self.resource_with_files(resource_id)? else {
            return Ok(None);
        };
        let approved = if rules.needs_approvals(&resource) {
            self.file_approvals(resource_id)?
        } else {
            ApprovedFiles::default()
        };
        rules
            .delivery_bundle(&resource, &bundle, &approved)
            .map(Some)
            .map_err(LibraryError::Invalid)
    }

    pub fn awaiting_approval(
        &self,
        rules: &dyn DeliveryRules,
        resource: &Resource,
        bundle: &CanonicalBundle,
    ) -> Result<Vec<InstallDecision>, LibraryError> {
        if !rules.needs_approvals(resource) {
            return Ok(Vec::new());
        }
        let approved = self.file_approvals(resource.id.as_str())?;
        let declined = self.file_declines(resource.id.as_str())?;
        Ok(rules
            .approvable_files(resource, bundle)
            .into_iter()
            .filter(|decision| {
                let kind = ApprovalKind::Permissions;
                !approved.approves(&decision.path, &decision.digest, kind)
                    && !declined.contains(&FileApproval {
                        path: decision.path.clone(),
                        digest: decision.digest.clone(),
                        kind,
                    })
            })
            .collect())
    }

    /// Every Resource whose current files wait for the user, in Resource id order: one entry
    /// each, with its waiting decisions ([`Self::awaiting_approval`]).
    ///
    /// Only a Resource whose metadata and entrypoint ask for approvals has its whole bundle read
    /// and verified; for the rest that one file decides, so reading every Resource's files on
    /// each change of the Library is avoided. A Resource whose files cannot be read or verified
    /// is left out and logged: it is not delivered, so nothing of it can wait.
    ///
    /// The answer is kept until the database changes: a Resource's files and the approvals
    /// recorded for them change only with a commit, and windows ask again on every change of
    /// the Library, most often with nothing new.
    pub fn waiting_approvals(
        &self,
        rules: &dyn DeliveryRules,
    ) -> Result<WaitingApprovals, LibraryError> {
        let generation = super::resource_index::read_generation(self)?;
        if let Some((read_at, waiting)) = self.waiting_approvals_cache.borrow().as_ref()
            && *read_at == generation
        {
            return Ok(waiting.clone());
        }
        let waiting = self.read_waiting_approvals(rules)?;
        *self.waiting_approvals_cache.borrow_mut() = Some((generation, waiting.clone()));
        Ok(waiting)
    }

    fn read_waiting_approvals(
        &self,
        rules: &dyn DeliveryRules,
    ) -> Result<WaitingApprovals, LibraryError> {
        let mut waiting = WaitingApprovals::default();
        let mut after = None::<String>;
        loop {
            let page = self.resource_ids_after(after.as_deref(), super::MAX_PAGE_SIZE)?;
            let Some(last) = page.last().cloned() else {
                break;
            };
            for resource_id in &page {
                let read = self
                    .asks_for_approvals(rules, resource_id)
                    .and_then(|asks| {
                        if asks {
                            self.resource_with_files(resource_id)
                        } else {
                            Ok(None)
                        }
                    });
                let (resource, bundle) = match read {
                    Ok(Some(found)) => found,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(
                            resource_id = %resource_id,
                            error = %error,
                            "left a Resource whose files cannot be read out of approvals"
                        );
                        continue;
                    }
                };
                let decisions = self.awaiting_approval(rules, &resource, &bundle)?;
                if !decisions.is_empty() {
                    waiting.resources.push(WaitingResource {
                        resource_id: resource.id.clone(),
                        name: resource.name.clone(),
                        kind: resource.kind,
                        decisions,
                    });
                }
            }
            after = Some(last);
        }
        Ok(waiting)
    }

    fn asks_for_approvals(
        &self,
        rules: &dyn DeliveryRules,
        resource_id: &str,
    ) -> Result<bool, LibraryError> {
        let Some(mut resource) = self.resource_metadata(resource_id)? else {
            return Ok(false);
        };
        let content = self.entrypoint_content(&resource)?;
        resource
            .hydrate_entrypoint_content(content)
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        Ok(rules.needs_approvals(&resource))
    }

    pub fn approve_files(
        &mut self,
        rules: &dyn DeliveryRules,
        resource: &Resource,
        bundle: &CanonicalBundle,
        approvals: &[FileApproval],
        approved_at_ms: i64,
        request_id: Option<&str>,
    ) -> Result<(), LibraryError> {
        self.decide_files(
            rules,
            resource,
            bundle,
            &FileDecisions {
                allowed: approvals,
                declined: &[],
            },
            approved_at_ms,
            request_id,
        )
    }

    /// Records the user's Don't allow for files of one Resource ([`Self::decide_files`]).
    pub fn decline_files(
        &mut self,
        rules: &dyn DeliveryRules,
        resource: &Resource,
        bundle: &CanonicalBundle,
        declines: &[FileApproval],
        declined_at_ms: i64,
    ) -> Result<(), LibraryError> {
        self.decide_files(
            rules,
            resource,
            bundle,
            &FileDecisions {
                allowed: &[],
                declined: declines,
            },
            declined_at_ms,
            None,
        )
    }

    /// Records what the user allowed and declined for one Resource in one transaction,
    /// consuming the command-line trust request `request_id` when it answers one.
    ///
    /// Every answer must be a current approvable file of the Resource at its current digest for
    /// that kind, answered once; anything else is a conflict and records nothing. An approval
    /// removes a decline of the same file and digest, and a decline removes an approval.
    pub fn decide_files(
        &mut self,
        rules: &dyn DeliveryRules,
        resource: &Resource,
        bundle: &CanonicalBundle,
        decisions: &FileDecisions<'_>,
        decided_at_ms: i64,
        request_id: Option<&str>,
    ) -> Result<(), LibraryError> {
        let answers = decisions.allowed.iter().chain(decisions.declined);
        if decisions.allowed.len() + decisions.declined.len() > MAX_APPROVALS_PER_GRANT {
            return Err(LibraryError::Invalid(format!(
                "one approval may name at most {MAX_APPROVALS_PER_GRANT} files"
            )));
        }
        if let Some(both) = decisions
            .allowed
            .iter()
            .find(|approval| decisions.declined.contains(approval))
        {
            return Err(LibraryError::Invalid(format!(
                "{} is both allowed and declined",
                both.path
            )));
        }
        let approvable = rules
            .approvable_files(resource, bundle)
            .iter()
            .flat_map(InstallDecision::approvals)
            .collect::<Vec<_>>();
        if let Some(stale) = answers.clone().find(|answer| !approvable.contains(answer)) {
            return Err(LibraryError::Conflict(format!(
                "{} changed since it was reviewed; review it again",
                stale.path
            )));
        }
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .context("begin file approval")?;
        let current = transaction
            .query_row(
                "SELECT json_extract(payload_json, '$.bundleDigest') FROM resources WHERE id = ?1",
                params![resource.id.as_str()],
                |row| row.get::<_, Option<String>>(0),
            )
            .context("read approved Resource")?;
        if current.as_deref() != Some(resource.bundle_digest.as_str()) {
            return Err(LibraryError::Conflict(
                "the Resource changed since it was reviewed; review it again".into(),
            ));
        }
        if let Some(request_id) = request_id {
            let consumed = transaction
                .execute(
                    "DELETE FROM content_proposals WHERE id = ?1 AND kind = 'trust'",
                    params![request_id],
                )
                .context("consume trust request")?;
            if consumed != 1 {
                return Err(LibraryError::Conflict(
                    "the request is no longer waiting".into(),
                ));
            }
        }
        insert_file_approvals(
            &transaction,
            resource.id.as_str(),
            decisions.allowed,
            decided_at_ms,
        )?;
        insert_file_declines(
            &transaction,
            resource.id.as_str(),
            decisions.declined,
            decided_at_ms,
        )?;
        prune_superseded(&transaction, resource)?;
        transaction.commit().context("commit file approval")
    }

    pub fn approve_user_files(
        &mut self,
        rules: &dyn DeliveryRules,
        resource: &Resource,
        bundle: &CanonicalBundle,
        made_by_user: impl Fn(&FileApproval) -> bool,
    ) -> Result<(), LibraryError> {
        let approvals = rules
            .approvable_files(resource, bundle)
            .iter()
            .flat_map(InstallDecision::approvals)
            .filter(|approval| made_by_user(approval))
            .collect::<Vec<_>>();
        if approvals.is_empty() {
            return self.prune_file_approvals(resource);
        }
        self.approve_files(rules, resource, bundle, &approvals, now_ms(), None)
    }

    /// Removes the approvals and declines of `resource` whose path and digest are in neither its
    /// current files nor any of its revisions. An answer never applies to other bytes; one kept
    /// for a past revision applies again only when exactly those bytes are restored.
    pub fn prune_file_approvals(&mut self, resource: &Resource) -> Result<(), LibraryError> {
        let transaction = self
            .connection
            .transaction()
            .context("begin file approval prune")?;
        prune_superseded(&transaction, resource)?;
        transaction.commit().context("commit file approval prune")
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FileDecisions<'a> {
    pub allowed: &'a [FileApproval],
    pub declined: &'a [FileApproval],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Decision {
    Allowed,
    Declined,
}

impl Decision {
    const ALL: [Self; 2] = [Self::Allowed, Self::Declined];

    const fn table(self) -> &'static str {
        match self {
            Self::Allowed => "file_approvals",
            Self::Declined => "file_declines",
        }
    }

    const fn opposite(self) -> Self {
        match self {
            Self::Allowed => Self::Declined,
            Self::Declined => Self::Allowed,
        }
    }
}

pub(crate) fn insert_file_approvals(
    connection: &Connection,
    resource_id: &str,
    approvals: &[FileApproval],
    approved_at_ms: i64,
) -> Result<(), LibraryError> {
    insert_file_decisions(
        connection,
        Decision::Allowed,
        resource_id,
        approvals,
        approved_at_ms,
    )
}

pub(crate) fn insert_file_declines(
    connection: &Connection,
    resource_id: &str,
    declines: &[FileApproval],
    declined_at_ms: i64,
) -> Result<(), LibraryError> {
    insert_file_decisions(
        connection,
        Decision::Declined,
        resource_id,
        declines,
        declined_at_ms,
    )
}

fn insert_file_decisions(
    connection: &Connection,
    decision: Decision,
    resource_id: &str,
    answers: &[FileApproval],
    at_ms: i64,
) -> Result<(), LibraryError> {
    let time_column = match decision {
        Decision::Allowed => "approved_at_ms",
        Decision::Declined => "declined_at_ms",
    };
    let mut replace = connection
        .prepare_cached(&format!(
            "DELETE FROM {} WHERE resource_id = ?1 AND path = ?2 AND file_digest = ?3
               AND kind = ?4",
            decision.opposite().table()
        ))
        .context("replace file decision")?;
    let mut record = connection
        .prepare_cached(&format!(
            "INSERT OR IGNORE INTO {} (resource_id, path, file_digest, kind, {time_column})
             VALUES (?1, ?2, ?3, ?4, ?5)",
            decision.table()
        ))
        .context("record file decision")?;
    for answer in answers {
        replace
            .execute(params![
                resource_id,
                answer.path,
                answer.digest,
                answer.kind.as_str()
            ])
            .context("replace file decision")?;
        record
            .execute(params![
                resource_id,
                answer.path,
                answer.digest,
                answer.kind.as_str(),
                at_ms.max(0)
            ])
            .context("record file decision")?;
    }
    Ok(())
}

fn prune_superseded(
    transaction: &rusqlite::Transaction<'_>,
    resource: &Resource,
) -> Result<(), LibraryError> {
    let current = serde_json::to_string(
        &resource
            .files
            .iter()
            .map(|file| [file.relative_path.as_str(), file.digest.as_str()])
            .collect::<Vec<_>>(),
    )
    .map_err(|source| LibraryError::Invalid(format!("could not encode current files: {source}")))?;
    for decision in Decision::ALL {
        transaction
            .execute(
                &format!(
                    "DELETE FROM {table}
                     WHERE resource_id = ?1
                       AND NOT EXISTS (
                           SELECT 1 FROM json_each(?2) AS file
                           WHERE json_extract(file.value, '$[0]') = {table}.path
                             AND json_extract(file.value, '$[1]') = {table}.file_digest
                       )
                       AND NOT EXISTS (
                           SELECT 1 FROM resource_revisions AS revision,
                                json_each(revision.payload_json, '$.files') AS file
                           WHERE revision.resource_id = {table}.resource_id
                             AND json_extract(file.value, '$.relativePath') = {table}.path
                             AND json_extract(file.value, '$.digest') = {table}.file_digest
                       )",
                    table = decision.table()
                ),
                params![resource.id.as_str(), current],
            )
            .context("prune superseded file decisions")?;
    }
    Ok(())
}
