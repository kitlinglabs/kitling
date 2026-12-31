//! Which Instruction a harness's instruction file belongs to when more than one has a record of
//! it: one found there, say, and one Kitling put over it later.

use super::{LibraryStore, query_vec, stored_harness, stored_scope};
use crate::LibraryError;
use domain::{harness::HarnessId, installation::ReceiptFile, resource::Scope};
use rusqlite::params;
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The records of instruction files that hold another Instruction's content now.
#[derive(Debug, Default)]
pub(super) struct SupersededInstructionFiles(HashSet<(String, HarnessId, Scope, String)>);

impl SupersededInstructionFiles {
    /// Whether the file at `path` is another Instruction's than `resource_id`'s.
    pub(super) fn holds(
        &self,
        resource_id: &str,
        harness: HarnessId,
        scope: Scope,
        path: &str,
    ) -> bool {
        !self.0.is_empty()
            && self
                .0
                .contains(&(resource_id.to_owned(), harness, scope, path.to_owned()))
    }
}

struct Record {
    resource_id: String,
    path: String,
    /// The digests of what was delivered; `None` for a file found there.
    delivered: Option<Vec<String>>,
}

impl LibraryStore {
    /// A file is read only when several Instructions have a record of it for one harness and
    /// scope, which is rare.
    pub(super) fn superseded_instruction_files(
        &self,
    ) -> Result<SupersededInstructionFiles, LibraryError> {
        let mut by_reader = HashMap::<(HarnessId, Scope), Vec<Record>>::new();
        for (resource_id, harness, scope, path, delivered) in query_vec(
            &self.connection,
            "SELECT record.resource_id, record.harness, record.scope, record.path, record.files
             FROM (
                 SELECT resource_id, harness, scope, real_path AS path, NULL AS files
                 FROM native_sources
                 WHERE status != 'missing'
                 UNION ALL
                 SELECT resource_id, harness, scope, artifact_root,
                        json_extract(extra_json, '$.files')
                 FROM installations
                 WHERE status NOT IN ('missing', 'not-installed')
             ) AS record
             JOIN resources ON resources.id = record.resource_id
             WHERE resources.kind = 'instruction' AND record.path IS NOT NULL",
            [],
            "query instruction files",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )? {
            let delivered = delivered
                .map(|files| serde_json::from_str::<Vec<ReceiptFile>>(&files))
                .transpose()
                .map_err(|error| {
                    LibraryError::Invalid(format!("an installation's files can't be read: {error}"))
                })?
                .map(|files| files.into_iter().map(|file| file.digest).collect());
            by_reader
                .entry((stored_harness(&harness)?, stored_scope(&scope)?))
                .or_default()
                .push(Record {
                    resource_id,
                    path,
                    delivered,
                });
        }
        let mut superseded = HashSet::new();
        for ((harness, scope), records) in by_reader {
            let first = &records[0].resource_id;
            if records.iter().all(|record| record.resource_id == *first) {
                continue;
            }
            let mut by_file = HashMap::<PathBuf, Vec<Record>>::new();
            for record in records {
                let path = Path::new(&record.path);
                let file = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
                by_file.entry(file).or_default().push(record);
            }
            for (file, records) in by_file {
                let resource_ids = records
                    .iter()
                    .map(|record| record.resource_id.as_str())
                    .collect::<BTreeSet<_>>();
                if resource_ids.len() < 2 {
                    continue;
                }
                let holder = self.instruction_file_holder(&file, &records)?;
                superseded.extend(
                    records
                        .into_iter()
                        .filter(|record| record.resource_id != holder)
                        .map(|record| (record.resource_id, harness, scope, record.path)),
                );
            }
        }
        Ok(SupersededInstructionFiles(superseded))
    }

    /// The Instruction whose content `file` has: its current version, else what Kitling delivered
    /// there. For a file with neither, or one that can't be read now, the one Kitling delivered.
    fn instruction_file_holder(
        &self,
        file: &Path,
        records: &[Record],
    ) -> Result<String, LibraryError> {
        let digest = engine::folder_access::refuse_waiting(file)
            .and_then(|()| std::fs::read(file))
            .ok()
            .map(|content| domain::digest::sha256_hex(&content));
        let mut best = None;
        for record in records {
            let is_current = match &digest {
                Some(digest) => self.is_current_entrypoint(&record.resource_id, digest)?,
                None => false,
            };
            let was_delivered = digest.as_ref().is_some_and(|digest| {
                record
                    .delivered
                    .as_ref()
                    .is_some_and(|files| files.contains(digest))
            });
            let rank = (
                is_current,
                was_delivered,
                record.delivered.is_some(),
                Reverse(record.resource_id.as_str()),
            );
            if best.is_none_or(|best| rank > best) {
                best = Some(rank);
            }
        }
        Ok(best.map_or_else(String::new, |(.., Reverse(resource_id))| {
            resource_id.to_owned()
        }))
    }

    fn is_current_entrypoint(&self, resource_id: &str, digest: &str) -> Result<bool, LibraryError> {
        let payload = query_vec(
            &self.connection,
            "SELECT payload_json FROM resources WHERE id = ?1",
            params![resource_id],
            "read an instruction's current version",
            |row| row.get::<_, Option<String>>(0),
        )?
        .into_iter()
        .flatten()
        .next();
        let resource =
            Self::decode_required_resource_payload(resource_id, payload.as_deref(), "instruction")?;
        Ok(resource
            .files
            .iter()
            .any(|file| file.relative_path == resource.entrypoint_path && file.digest == digest))
    }
}
