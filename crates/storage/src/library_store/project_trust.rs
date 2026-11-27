//! Machine-local Project trust: which Projects the user trusts on this machine and the scripts
//! reviewed when trusting each one.
//!
//! These rows are outside the authority value, so they never reach a portable export or a sync
//! payload. Removing a Project removes its trust and reviewed files through foreign keys. The
//! engine decides what they withhold (`engine::project_trust`).

use super::{LibraryError, LibraryStore, sqlite_error};
use crate::authoring::{CANONICAL_DIR, RESOURCES_DIR};
use domain::trust::{script_by_name, starts_with_shebang};
use domain::{
    library::{ProjectTrust, ReviewedFile, ReviewedResource},
    resource::Resource,
};
use engine::ports::DeliveryRules;
use engine::project_trust::{ProjectResourceReview, source_project_ids, withholding_projects};
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;

/// Most scripts one trust grant may record.
const MAX_TRUSTED_SCRIPTS: usize = 4_096;

/// The reviewed-file columns `project_trust_records` reads.
const REVIEWED_FILE_COLUMNS: &str =
    "SELECT project_id, resource_id, path, file_digest, executable FROM project_trust_files";

/// Project-scope native sources, by owning Resource. Missing sources count: a Resource adopted
/// from a Project stays that Project's after its files disappear.
const PROJECT_SOURCE_RESOURCES_SQL: &str =
    "SELECT DISTINCT resource_id FROM native_sources WHERE scope = 'project'";

impl LibraryStore {
    /// Returns every Project trust record. With `resource_id`, each record lists only that
    /// Resource's reviewed files.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the trust rows cannot be read.
    pub fn project_trust_records(
        &self,
        resource_id: Option<&str>,
    ) -> Result<Vec<ProjectTrust>, LibraryError> {
        let mut records = self
            .trusted_project_ids()?
            .into_iter()
            .map(|project_id| (project_id, BTreeSet::new()))
            .collect::<BTreeMap<String, BTreeSet<ReviewedFile>>>();
        let mut statement = match resource_id {
            Some(_) => self
                .connection
                .prepare(&format!("{REVIEWED_FILE_COLUMNS} WHERE resource_id = ?1")),
            None => self.connection.prepare(REVIEWED_FILE_COLUMNS),
        }
        .map_err(|source| sqlite_error("prepare reviewed Project files", source))?;
        let row = |row: &rusqlite::Row<'_>| {
            Ok((
                row.get::<_, String>(0)?,
                ReviewedFile {
                    resource_id: row.get(1)?,
                    path: row.get(2)?,
                    digest: row.get(3)?,
                    executable: row.get(4)?,
                },
            ))
        };
        let files = match resource_id {
            Some(resource_id) => statement.query_map(params![resource_id], row),
            None => statement.query_map([], row),
        }
        .map_err(|source| sqlite_error("read reviewed Project files", source))?;
        for file in files {
            let (project_id, file) =
                file.map_err(|source| sqlite_error("decode reviewed Project file", source))?;
            if let Some(reviewed) = records.get_mut(&project_id) {
                reviewed.insert(file);
            }
        }
        Ok(records
            .into_iter()
            .map(|(project_id, files)| ProjectTrust { project_id, files })
            .collect())
    }

    /// The Projects the user trusts on this machine.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the trust rows cannot be read.
    pub fn trusted_project_ids(&self) -> Result<BTreeSet<String>, LibraryError> {
        self.connection
            .prepare("SELECT project_id FROM project_trust")
            .map_err(|source| sqlite_error("prepare Project trust", source))?
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|source| sqlite_error("read Project trust", source))?
            .collect::<Result<BTreeSet<_>, _>>()
            .map_err(|source| sqlite_error("decode Project trust", source))
    }

    /// Returns the Resources adopted from `project_id` (sources live or missing), in id order.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the source rows cannot be read.
    pub fn project_source_resource_ids(
        &self,
        project_id: &str,
    ) -> Result<Vec<String>, LibraryError> {
        self.connection
            .prepare(&format!(
                "{PROJECT_SOURCE_RESOURCES_SQL} AND project_id = ?1 ORDER BY resource_id"
            ))
            .map_err(|source| sqlite_error("prepare Project Resources", source))?
            .query_map(params![project_id], |row| row.get::<_, String>(0))
            .map_err(|source| sqlite_error("read Project Resources", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| sqlite_error("decode Project Resources", source))
    }

    /// Returns the indexed metadata of every Resource adopted from any Project, without opening
    /// canonical files.
    ///
    /// # Errors
    ///
    /// Returns a storage error when a Resource row cannot be read or decoded.
    pub(super) fn project_source_resources(&self) -> Result<Vec<Resource>, LibraryError> {
        let rows = self
            .connection
            .prepare(&format!(
                "SELECT id, payload_json FROM resources WHERE id IN ({PROJECT_SOURCE_RESOURCES_SQL})
                 ORDER BY id"
            ))
            .map_err(|source| sqlite_error("prepare Project Resource metadata", source))?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(|source| sqlite_error("read Project Resource metadata", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| sqlite_error("decode Project Resource metadata", source))?;
        let mut resources = Vec::with_capacity(rows.len());
        for (id, payload) in rows {
            if let Some(resource) = Self::decode_resource_payload(&id, payload.as_deref())? {
                resources.push(resource);
            }
        }
        Ok(resources)
    }

    /// The script files of `resource`'s canonical bundle, by the harness trust flags: executable,
    /// a script extension, or a shebang. Files `reviewed` already covers are skipped unopened,
    /// and only files that are scripts by neither mode nor name are opened, for their first two
    /// bytes. `None` when such a file cannot be read.
    pub(crate) fn resource_scripts(
        &self,
        resource: &Resource,
        reviewed: Option<&ProjectTrust>,
    ) -> Option<Vec<ReviewedFile>> {
        let root = self
            .data_root
            .join(RESOURCES_DIR)
            .join(resource.id.as_str())
            .join(CANONICAL_DIR);
        let mut scripts = Vec::new();
        for file in &resource.files {
            let current = ReviewedFile::of(resource.id.as_str(), file);
            if reviewed.is_some_and(|trust| trust.reviewed(&current)) {
                continue;
            }
            let script = script_by_name(&file.relative_path, file.executable) || {
                let mut prefix = [0_u8; 2];
                let mut opened = std::fs::File::open(root.join(&file.relative_path)).ok()?;
                let read = opened.read(&mut prefix).ok()?;
                starts_with_shebang(&prefix[..read])
            };
            if script {
                scripts.push(current);
            }
        }
        Some(scripts)
    }

    /// The Projects among `resource`'s sources that withhold it from delivery. Only files a
    /// trusted Project did not review are examined.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the trust rows cannot be read.
    pub fn withholding_projects(&self, resource: &Resource) -> Result<Vec<String>, LibraryError> {
        if source_project_ids(resource).is_empty() {
            return Ok(Vec::new());
        }
        let trusts = self.project_trust_records(Some(resource.id.as_str()))?;
        Ok(withholding_projects(resource, &trusts, |trust| {
            self.resource_scripts(resource, Some(trust))
        })
        .into_iter()
        .map(str::to_owned)
        .collect())
    }

    /// Every Project that withholds at least one Resource adopted from it, in one pass over the
    /// Project Resources' indexed metadata. Steady state opens no canonical file: an untrusted
    /// Project withholds without reading, and a trusted one reads only files it did not review.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the trust or Resource rows cannot be read.
    pub(super) fn projects_needing_trust(&self) -> Result<BTreeSet<String>, LibraryError> {
        let trusts = self.project_trust_records(None)?;
        let mut withholding = BTreeSet::new();
        for resource in self.project_source_resources()? {
            withholding.extend(
                withholding_projects(&resource, &trusts, |trust| {
                    self.resource_scripts(&resource, Some(trust))
                })
                .into_iter()
                .map(str::to_owned),
            );
        }
        Ok(withholding)
    }

    /// Reads every Resource adopted from `project_id` for review. A Resource whose canonical
    /// files cannot be verified is reported with no scripts, which keeps it withheld.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Resource rows cannot be read.
    pub fn project_resource_reviews(
        &self,
        rules: &dyn DeliveryRules,
        project_id: &str,
    ) -> Result<Vec<ProjectResourceReview>, LibraryError> {
        let ids = self
            .project_source_resource_ids(project_id)?
            .into_iter()
            .collect::<BTreeSet<_>>();
        let mut reviews = Vec::new();
        for metadata in self
            .project_source_resources()?
            .into_iter()
            .filter(|resource| ids.contains(resource.id.as_str()))
        {
            let review = match self.resource(metadata.id.as_str()) {
                Ok(Some(resource)) => {
                    let scripts = self.resource_scripts(&resource, None);
                    let script_labels = scripts
                        .iter()
                        .flatten()
                        .map(|script| format!("{}/{}", resource.slug, script.path))
                        .collect();
                    ProjectResourceReview {
                        capability_fields: rules
                            .capability_fields(resource.kind, &resource.entrypoint_content)
                            .len(),
                        resource,
                        scripts,
                        script_labels,
                    }
                }
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(%error, "a Project Resource could not be read for trust review");
                    ProjectResourceReview {
                        resource: metadata,
                        scripts: None,
                        script_labels: Vec::new(),
                        capability_fields: 0,
                    }
                }
            };
            reviews.push(review);
        }
        Ok(reviews)
    }

    /// Records that the user trusts `project_id`, replacing any earlier record with every file
    /// of the reviewed Resources.
    ///
    /// The grant binds to what was reviewed: inside the write transaction, the Project's
    /// Resources and bundle digests must equal `resources`, every one must be readable, and its
    /// scripts must equal `scripts`. Anything else is a conflict and records nothing.
    ///
    /// # Errors
    ///
    /// Returns a not-found error for an unknown Project, a conflict when the Project's files
    /// changed or cannot be read, an invalid error for too many scripts, and a storage error
    /// when the rows cannot be written.
    pub fn trust_project(
        &mut self,
        rules: &dyn DeliveryRules,
        project_id: &str,
        resources: &[ReviewedResource],
        scripts: &[ReviewedFile],
        trusted_at_ms: i64,
    ) -> Result<(), LibraryError> {
        if scripts.len() > MAX_TRUSTED_SCRIPTS {
            return Err(LibraryError::Invalid(format!(
                "a Project trust grant may review at most {MAX_TRUSTED_SCRIPTS} scripts"
            )));
        }
        self.ensure_library_ready()?;
        let changed = || {
            LibraryError::Conflict(
                "the Project's files changed since they were reviewed; review them again".into(),
            )
        };
        // Verify every Resource's bytes before taking the write lock; the digests are compared
        // again inside the transaction.
        let reviews = self.project_resource_reviews(rules, project_id)?;
        let mut current_scripts = Vec::new();
        for review in &reviews {
            current_scripts.extend(review.scripts.clone().ok_or_else(changed)?);
        }
        current_scripts.sort();
        let mut reviewed_scripts = scripts.to_vec();
        reviewed_scripts.sort();
        reviewed_scripts.dedup();
        if current_scripts != reviewed_scripts {
            return Err(changed());
        }
        let mut reviewed_resources = resources.to_vec();
        reviewed_resources.sort();
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin Project trust", source))?;
        let known = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
                params![project_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|source| sqlite_error("find trusted Project", source))?;
        if !known {
            return Err(LibraryError::NotFound(format!(
                "project {project_id} was not found"
            )));
        }
        let current_resources = project_resource_digests(&transaction, project_id)?;
        let reviewed_now = reviews
            .iter()
            .map(|review| ReviewedResource {
                resource_id: review.resource.id.to_string(),
                bundle_digest: review.resource.bundle_digest.to_string(),
            })
            .collect::<BTreeSet<_>>();
        if current_resources != reviewed_resources
            || reviewed_now != current_resources.iter().cloned().collect()
        {
            return Err(changed());
        }
        transaction
            .execute(
                "DELETE FROM project_trust_files WHERE project_id = ?1",
                params![project_id],
            )
            .map_err(|source| sqlite_error("clear reviewed Project scripts", source))?;
        transaction
            .execute(
                "INSERT INTO project_trust (project_id, trusted_at_ms) VALUES (?1, ?2)
                 ON CONFLICT(project_id) DO UPDATE SET trusted_at_ms = excluded.trusted_at_ms",
                params![project_id, trusted_at_ms.max(0)],
            )
            .map_err(|source| sqlite_error("record Project trust", source))?;
        // Every file of the reviewed Resources is recorded, so later checks examine only the
        // files that changed since.
        let reviewed_files = reviews.iter().flat_map(|review| {
            review
                .resource
                .files
                .iter()
                .map(|file| ReviewedFile::of(review.resource.id.as_str(), file))
        });
        for file in reviewed_files {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO project_trust_files
                         (project_id, resource_id, path, file_digest, executable)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        project_id,
                        file.resource_id,
                        file.path,
                        file.digest,
                        file.executable
                    ],
                )
                .map_err(|source| sqlite_error("record reviewed Project file", source))?;
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit Project trust", source))
    }
}

/// The Resources adopted from `project_id` with their current bundle digests, sorted, read in
/// the caller's transaction.
fn project_resource_digests(
    transaction: &rusqlite::Transaction<'_>,
    project_id: &str,
) -> Result<Vec<ReviewedResource>, LibraryError> {
    let mut current = transaction
        .prepare(&format!(
            "SELECT id, json_extract(payload_json, '$.bundleDigest') FROM resources
             WHERE id IN ({PROJECT_SOURCE_RESOURCES_SQL} AND project_id = ?1)"
        ))
        .map_err(|source| sqlite_error("prepare reviewed Project Resources", source))?
        .query_map(params![project_id], |row| {
            Ok(ReviewedResource {
                resource_id: row.get(0)?,
                bundle_digest: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            })
        })
        .map_err(|source| sqlite_error("read reviewed Project Resources", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| sqlite_error("decode reviewed Project Resources", source))?;
    current.sort();
    Ok(current)
}
