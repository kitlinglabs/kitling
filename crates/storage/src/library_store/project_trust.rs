//! Machine-local Project trust: which Projects the user trusts on this machine and the scripts
//! reviewed when trusting each one.
//!
//! These rows are outside the authority value, so they never reach a portable export or a sync
//! payload. Removing a Project removes its trust and reviewed files through foreign keys. The
//! engine decides what they withhold (`engine::project_trust`).

use super::SqliteResultExt as _;
use super::{LibraryError, LibraryStore};
use crate::authoring::{CANONICAL_DIR, RESOURCES_DIR};
use domain::trust::{script_by_name, starts_with_shebang};
use domain::{
    library::{ProjectTrust, ReviewedFile, ReviewedResource},
    resource::Resource,
};
use engine::canonical_bundle::CanonicalBundle;
use engine::install_preview::PermissionsAsk;
use engine::ports::DeliveryRules;
use engine::project_trust::{
    ProjectPermission, ProjectResourceReview, source_project_ids, withholding_projects,
};
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;

const MAX_TRUSTED_SCRIPTS: usize = 4_096;

const REVIEWED_FILE_COLUMNS: &str =
    "SELECT project_id, resource_id, path, file_digest, executable FROM project_trust_files";

const PROJECT_SOURCE_RESOURCES_SQL: &str =
    "SELECT DISTINCT resource_id FROM native_sources WHERE scope = 'project'";

impl LibraryStore {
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
                .prepare_cached(&format!("{REVIEWED_FILE_COLUMNS} WHERE resource_id = ?1")),
            None => self.connection.prepare_cached(REVIEWED_FILE_COLUMNS),
        }
        .context("prepare reviewed Project files")?;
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
        .context("read reviewed Project files")?;
        for file in files {
            let (project_id, file) = file.context("decode reviewed Project file")?;
            if let Some(reviewed) = records.get_mut(&project_id) {
                reviewed.insert(file);
            }
        }
        Ok(records
            .into_iter()
            .map(|(project_id, files)| ProjectTrust { project_id, files })
            .collect())
    }

    pub fn trusted_project_ids(&self) -> Result<BTreeSet<String>, LibraryError> {
        Ok(super::query_vec(
            &self.connection,
            "SELECT project_id FROM project_trust",
            [],
            "read Project trust",
            |row| row.get::<_, String>(0),
        )?
        .into_iter()
        .collect())
    }

    pub fn project_source_resource_ids(
        &self,
        project_id: &str,
    ) -> Result<Vec<String>, LibraryError> {
        super::query_vec(
            &self.connection,
            &format!("{PROJECT_SOURCE_RESOURCES_SQL} AND project_id = ?1 ORDER BY resource_id"),
            params![project_id],
            "read Project Resources",
            |row| row.get::<_, String>(0),
        )
    }

    pub(super) fn project_source_resources(&self) -> Result<Vec<Resource>, LibraryError> {
        let rows = super::query_vec(
            &self.connection,
            &format!(
                "SELECT id, payload_json FROM resources WHERE id IN ({PROJECT_SOURCE_RESOURCES_SQL})
                 ORDER BY id"
            ),
            [],
            "read Project Resource metadata",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )?;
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
            let review = match self.resource_with_files(metadata.id.as_str()) {
                Ok(Some((resource, bundle))) => {
                    let scripts = Some(bundle_scripts(&resource, &bundle));
                    let script_labels = scripts
                        .iter()
                        .flatten()
                        .map(|script| format!("{}/{}", resource.slug, script.path))
                        .collect();
                    let permissions = rules
                        .approvable_files(&resource, &bundle)
                        .into_iter()
                        .filter_map(|decision| {
                            Some(ProjectPermission {
                                resource_slug: resource.slug.to_string(),
                                path: decision.path,
                                ask: decision.permissions?,
                            })
                        })
                        .collect::<Vec<_>>();
                    let capability_fields = permissions
                        .iter()
                        .map(|permission| match &permission.ask {
                            PermissionsAsk::Fields(fields) => fields.len(),
                            PermissionsAsk::Unreadable => 1,
                        })
                        .sum::<usize>()
                        .max(
                            rules
                                .capability_fields(resource.kind, &resource.entrypoint_content)
                                .len(),
                        );
                    ProjectResourceReview {
                        capability_fields,
                        permissions,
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
                        permissions: Vec::new(),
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
            .context("begin Project trust")?;
        let known = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
                params![project_id],
                |row| row.get::<_, bool>(0),
            )
            .context("find trusted Project")?;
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
            .context("clear reviewed Project scripts")?;
        transaction
            .execute(
                "INSERT INTO project_trust (project_id, trusted_at_ms) VALUES (?1, ?2)
                 ON CONFLICT(project_id) DO UPDATE SET trusted_at_ms = excluded.trusted_at_ms",
                params![project_id, trusted_at_ms.max(0)],
            )
            .context("record Project trust")?;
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
                .context("record reviewed Project file")?;
        }
        transaction.commit().context("commit Project trust")
    }
}

/// [`LibraryStore::resource_scripts`] for every file of `resource`, from the verified `bundle`
/// already in memory, so no canonical file is opened again.
fn bundle_scripts(resource: &Resource, bundle: &CanonicalBundle) -> Vec<ReviewedFile> {
    resource
        .files
        .iter()
        .filter(|file| {
            script_by_name(&file.relative_path, file.executable)
                || bundle
                    .files()
                    .iter()
                    .find(|content| content.relative_path == file.relative_path)
                    .is_some_and(|content| starts_with_shebang(&content.content))
        })
        .map(|file| ReviewedFile::of(resource.id.as_str(), file))
        .collect()
}

fn project_resource_digests(
    transaction: &rusqlite::Transaction<'_>,
    project_id: &str,
) -> Result<Vec<ReviewedResource>, LibraryError> {
    let mut current = super::query_vec(
        transaction,
        &format!(
            "SELECT id, json_extract(payload_json, '$.bundleDigest') FROM resources
             WHERE id IN ({PROJECT_SOURCE_RESOURCES_SQL} AND project_id = ?1)"
        ),
        params![project_id],
        "read reviewed Project Resources",
        |row| {
            Ok(ReviewedResource {
                resource_id: row.get(0)?,
                bundle_digest: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            })
        },
    )?;
    current.sort();
    Ok(current)
}
