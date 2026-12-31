//! Reviews the edits made in harness folders to copies Kitling delivered of one Resource.
//!
//! A copy's edit is read against the version its receipt delivered. Where the render holds less
//! than the Library (a Codex prompt has no description) the edit is merged: what the copy
//! changed is taken, what it can't hold is kept.

use super::{SqliteLibraryBackend, copy_files::CopyFiles};
use domain::skill_frontmatter::{after_leading_comments, frontmatter_span};
use domain::{
    discovery::DiscoveryFile,
    installation::{HarnessTarget, InstallationReceipt},
    library::Project,
    resource::{Resource, ResourceFile},
    revision::ResourceRevision,
    three_way::{FileAspect, ThreeWayClassification, ThreeWayFiles, plan_three_way},
};
use engine::canonical_bundle::{CanonicalBundle, CanonicalBundleFile};
use engine::read_models::TakenCopyReason;
use engine::target_application::DeliveryBundle;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const DELIVERED_VERSIONS_SEARCHED: usize = 20;

#[derive(Clone, Debug, Eq, PartialEq)]
struct FileBytes {
    content: Vec<u8>,
    executable: bool,
    media_type: String,
}

type Files = BTreeMap<String, FileBytes>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum EditHold {
    AutoSync,
    /// Left untouched because the copy cannot be read, another Resource holds the same path, or
    /// it lives in an untrusted Project.
    Residual(TakenCopyReason),
}

#[derive(Debug, Default)]
pub(super) struct EditReview {
    pub(super) adopt: Option<(InstallationReceipt, CopyFiles)>,
    pub(super) holds: Vec<(InstallationReceipt, EditHold)>,
    /// The links to the copy `adopt` takes the edit from.
    pub(super) links: Vec<InstallationReceipt>,
}

impl EditReview {
    pub(super) fn hold(&self, receipt: &InstallationReceipt) -> Option<&EditHold> {
        self.holds
            .iter()
            .find(|(held, _)| held.id == receipt.id)
            .map(|(_, reason)| reason)
    }

    pub(super) fn residual_reason(
        &self,
        receipt: &InstallationReceipt,
    ) -> Option<&TakenCopyReason> {
        match self.hold(receipt)? {
            EditHold::Residual(reason) => Some(reason),
            EditHold::AutoSync => None,
        }
    }
}

pub(super) struct ReviewContext<'a> {
    pub(super) targets: &'a [HarnessTarget],
    pub(super) projects: &'a [Project],
    pub(super) trusted: &'a BTreeSet<String>,
    pub(super) withheld_by: Option<&'a str>,
    pub(super) own_copy: bool,
    /// Targets a harness plugin already provides the Resource to: an edit there is never taken
    /// in on its own.
    pub(super) plugin_provided: &'a [engine::read_models::PluginProvidedTarget],
}

impl SqliteLibraryBackend {
    pub(super) fn review_edits(
        &self,
        resource: &Resource,
        receipts: &[&InstallationReceipt],
        context: &ReviewContext<'_>,
    ) -> EditReview {
        let agent_writes = self.edit_flow.agent_writes();
        let reviewed = receipts
            .iter()
            .map(|receipt| {
                (
                    *receipt,
                    self.review_copy(resource, receipt, context, agent_writes),
                )
            })
            .collect::<Vec<_>>();
        let edits = reviewed
            .iter()
            .filter_map(|(receipt, review)| Some((*receipt, review.as_ref().ok()?)))
            .collect::<Vec<_>>();
        let mut review = EditReview {
            holds: reviewed
                .iter()
                .filter_map(|(receipt, review)| {
                    Some(((*receipt).clone(), review.as_ref().err()?.clone()))
                })
                .collect(),
            ..EditReview::default()
        };
        let Some((first, edit)) = edits.first() else {
            return review;
        };
        if edits
            .iter()
            .all(|(_, other)| other.kept_digest == edit.kept_digest)
        {
            // A link to the adopted copy holds the edit itself: there is nothing to settle there.
            let is_a_link_to_it = |receipt: &InstallationReceipt, hold: &EditHold| {
                matches!(hold, EditHold::AutoSync)
                    && receipt.linked_alias.is_some()
                    && !context
                        .plugin_provided
                        .iter()
                        .any(|provided| provided.target_id == receipt.target_id)
                    && super::copy_files::same_path(
                        Path::new(&receipt.artifact_root),
                        Path::new(&first.artifact_root),
                    )
            };
            let (links, holds) = std::mem::take(&mut review.holds)
                .into_iter()
                .partition(|(receipt, hold)| is_a_link_to_it(receipt, hold));
            review.holds = holds;
            review.links = links.into_iter().map(|(receipt, _)| receipt).collect();
            review.adopt = Some(((*first).clone(), (*edit).clone()));
            return review;
        }
        for (receipt, _) in &edits {
            review.holds.push(((*receipt).clone(), EditHold::AutoSync));
        }
        review
    }

    /// The Library-form edit for a delivered copy whose raw files were already read from disk and
    /// verified against a plan's fingerprint, or `None` when it cannot be read against its
    /// delivered version.
    pub(super) fn copy_edit_from_raw(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        raw_files: &[DiscoveryFile],
        single_file: bool,
    ) -> Option<CopyFiles> {
        let copy = copy_files_from_discovery(raw_files, single_file, resource).ok()?;
        let (_, _, edit) =
            self.edit_from_delivery(resource, receipt, target, &copy, single_file)?;
        Some(copy_files(&edit))
    }

    /// The person's own copy at `target` as a version of `resource`: what it changes against what
    /// delivery would write there now is taken, and what delivery can't hold there is kept.
    pub(super) fn library_form_of_copy(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
        raw_files: &[DiscoveryFile],
        single_file: bool,
    ) -> Option<CopyFiles> {
        let copy = copy_files_from_discovery(raw_files, single_file, resource).ok()?;
        let head = self.library_files(resource)?;
        let delivery = self
            .with_index_store(|store| {
                store.delivery_resource_with_files(&crate::RULES, resource.id.as_str())
            })
            .ok()??;
        let artifact =
            harnesses::catalog::render(&delivery.resource, &delivery.bundle, target).ok()?;
        let rendered = rendered_files(&artifact, &delivery.resource.entrypoint_path, &head);
        let copy = copy_in_library_paths(&copy, &rendered, resource, single_file);
        let entrypoint = &resource.entrypoint_path;
        let mut edit = edit_of(&head, &rendered, &copy, entrypoint)?;
        // Merging can move blank lines; the person's own bytes are kept where they say the same.
        if let (Some(merged), Some(copied)) = (edit.get(entrypoint), copy.get(entrypoint))
            && says_the_same(&merged.content, &copied.content)
        {
            edit.insert(entrypoint.clone(), copied.clone());
        }
        Some(copy_files(&edit))
    }

    /// The digest of a copy that holds exactly what Kitling writes at `target` for `resource`'s
    /// current version.
    pub(super) fn rendered_head_digest(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
    ) -> Option<String> {
        let head = self.library_files(resource)?;
        let delivery = self
            .with_index_store(|store| {
                store.delivery_resource_with_files(&crate::RULES, resource.id.as_str())
            })
            .ok()??;
        let artifact =
            harnesses::catalog::render(&delivery.resource, &delivery.bundle, target).ok()?;
        let written = rendered_files(&artifact, &delivery.resource.entrypoint_path, &head)
            .files
            .into_iter()
            .map(|(path, _, file)| (path, file))
            .collect::<Files>();
        Some(copy_files(&written).copy_digest)
    }

    fn library_files(&self, resource: &Resource) -> Option<Files> {
        let bundle = storage::load_resource_files(&self.data_root, resource).ok()?;
        Some(
            bundle
                .files()
                .iter()
                .map(|file| {
                    (
                        file.relative_path.clone(),
                        FileBytes {
                            content: file.content.clone(),
                            executable: file.executable,
                            media_type: file.media_type.clone(),
                        },
                    )
                })
                .collect(),
        )
    }

    /// The version `raw_files` make of `resource`: their edit to what was delivered, merged with
    /// any later Library version. `None` when it can't be read against its delivered version, or
    /// the two changed the same lines.
    pub(super) fn merged_edit_from_raw(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        raw_files: &[DiscoveryFile],
        single_file: bool,
    ) -> Option<CopyFiles> {
        let copy = copy_files_from_discovery(raw_files, single_file, resource).ok()?;
        self.edit_against_delivery(resource, receipt, target, &copy, single_file)
            .ok()
    }

    fn review_copy(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        context: &ReviewContext<'_>,
        agent_writes: bool,
    ) -> Result<CopyFiles, EditHold> {
        let target = crate::target_of(context.targets, receipt).ok_or(EditHold::AutoSync)?;
        // A copy at a Target a harness plugin provides is the user's to keep: Kitling never
        // takes it in.
        if context
            .plugin_provided
            .iter()
            .any(|provided| provided.target_id == receipt.target_id)
        {
            return Err(EditHold::AutoSync);
        }
        let untrusted = target
            .project_id
            .as_deref()
            .filter(|project| !context.trusted.contains(*project))
            .or(context.withheld_by);
        if let Some(project_id) = untrusted {
            let project = context
                .projects
                .iter()
                .find(|project| project.id == project_id)
                .map_or_else(|| project_id.to_owned(), |project| project.name.clone());
            return Err(EditHold::Residual(TakenCopyReason::UntrustedProject {
                project_id: project_id.to_owned(),
                project,
            }));
        }
        if let Some((_, other)) = self.other_holder_for_receipt(&resource.id, receipt) {
            return Err(EditHold::Residual(TakenCopyReason::NameInUse(other)));
        }
        let path = Path::new(&receipt.artifact_root);
        let single_file = path.is_file();
        // Before the other checks, so an unreadable copy is never auto-synced.
        let copy = read_copy(path, resource)
            .map_err(|why| EditHold::Residual(TakenCopyReason::Unreadable(why)))?;
        if !agent_writes {
            return Err(EditHold::AutoSync);
        }
        if receipt.linked_alias.is_some() || context.own_copy {
            return Err(EditHold::AutoSync);
        }
        self.edit_against_delivery(resource, receipt, target, &copy, single_file)
    }

    fn edit_against_delivery(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        copy: &Files,
        single_file: bool,
    ) -> Result<CopyFiles, EditHold> {
        let (base, head, edit) = self
            .edit_from_delivery(resource, receipt, target, copy, single_file)
            .ok_or(EditHold::AutoSync)?;
        let merged = if base == head {
            edit
        } else {
            merge_with_head(&base, &head, &edit).map_err(|_| EditHold::AutoSync)?
        };
        Ok(copy_files(&merged))
    }

    fn edit_from_delivery(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        copy: &Files,
        single_file: bool,
    ) -> Option<(Files, Files, Files)> {
        let head = self.library_files(resource)?;
        let (base, rendered) = self
            .delivered_head(resource, receipt, target, &head)
            .or_else(|| self.delivered_version(resource, receipt, target))?;
        let copy = copy_in_library_paths(copy, &rendered, resource, single_file);
        let edit = edit_of(&base, &rendered, &copy, &resource.entrypoint_path)?;
        Some((base, head, edit))
    }

    fn delivered_head(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        head: &Files,
    ) -> Option<(Files, Rendered)> {
        let delivery = self
            .with_index_store(|store| {
                store.delivery_resource_with_files(&crate::RULES, resource.id.as_str())
            })
            .ok()??;
        render_at(&delivery, target, receipt, head).map(|rendered| (head.clone(), rendered))
    }

    fn delivered_version(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
    ) -> Option<(Files, Rendered)> {
        let (revisions, approved) = self
            .with_index_store(|store| {
                Ok((
                    store.resource_revisions(resource.id.as_str(), DELIVERED_VERSIONS_SEARCHED)?,
                    store.file_approvals(resource.id.as_str())?,
                ))
            })
            .ok()?;
        let single_file = receipt.files.len() == 1
            && Path::new(&receipt.artifact_root)
                .file_name()
                .is_some_and(|name| name.to_str() == Some(receipt.files[0].relative_path.as_str()))
            && Path::new(&receipt.artifact_root).is_file();
        let library_path = |delivered: &str| {
            if single_file {
                resource.entrypoint_path.clone()
            } else {
                delivered.to_owned()
            }
        };
        let load = |revision: &ResourceRevision| {
            self.with_index_store(|store| {
                store.revision_files(&resource.id, revision.revision_id())
            })
            .ok()
            .map(|read| {
                read.files
                    .into_iter()
                    .map(|file| {
                        let content = match file.content {
                            engine::read_models::RevisionFileContent::Text(text) => {
                                text.into_bytes()
                            }
                            engine::read_models::RevisionFileContent::Binary(bytes) => bytes,
                        };
                        (
                            file.relative_path,
                            FileBytes {
                                content,
                                executable: file.executable,
                                media_type: file.media_type,
                            },
                        )
                    })
                    .collect::<Files>()
            })
        };
        let verbatim = revisions.iter().find(|revision| {
            receipt.files.iter().all(|delivered| {
                revision.files.iter().any(|file| {
                    file.relative_path == library_path(&delivered.relative_path)
                        && file.digest == delivered.digest
                        && file.executable == delivered.executable
                })
            })
        });
        if let Some(revision) = verbatim {
            let files = load(revision)?;
            let rendered = Rendered {
                files: receipt
                    .files
                    .iter()
                    .filter_map(|delivered| {
                        let path = library_path(&delivered.relative_path);
                        let file = files.get(&path)?.clone();
                        Some((delivered.relative_path.clone(), path, file))
                    })
                    .collect(),
            };
            return Some((files, rendered));
        }
        revisions.iter().find_map(|revision| {
            let files = load(revision)?;
            let mut version = resource.clone();
            let entrypoint = files.get(&resource.entrypoint_path)?;
            version
                .hydrate_entrypoint_content(String::from_utf8(entrypoint.content.clone()).ok()?)
                .ok()?;
            let bundle = CanonicalBundle::from_verified_files(
                files
                    .iter()
                    .map(|(path, file)| CanonicalBundleFile {
                        relative_path: path.clone(),
                        content: file.content.clone(),
                        executable: file.executable,
                        media_type: file.media_type.clone(),
                    })
                    .collect(),
            )
            .ok()?;
            let delivery =
                harnesses::file_approvals::delivery_bundle(&version, &bundle, &approved).ok()?;
            render_at(&delivery, target, receipt, &files).map(|rendered| (files, rendered))
        })
    }
}

/// What delivery of `delivery` wrote for `receipt`, `None` when the receipt records something
/// else: under the name its copy has, which for one an earlier Kitling delivered is not the one
/// delivery uses now, and with the heading an earlier Kitling added.
fn render_at(
    delivery: &DeliveryBundle,
    target: &HarnessTarget,
    receipt: &InstallationReceipt,
    library: &Files,
) -> Option<Rendered> {
    let copy = Path::new(&receipt.artifact_root);
    let former_name = SqliteLibraryBackend::is_former_copy(&delivery.resource, receipt, target)
        .then(|| {
            let is_file = receipt
                .files
                .first()
                .is_some_and(|file| Path::new(&file.absolute_path) == copy);
            if is_file {
                copy.file_stem()
            } else {
                copy.file_name()
            }?
            .to_str()
        })
        .flatten();
    let artifact = former_name
        .map_or_else(
            || harnesses::catalog::render(&delivery.resource, &delivery.bundle, target),
            |name| {
                harnesses::catalog::render_named(
                    &delivery.resource,
                    &delivery.bundle,
                    target,
                    name.to_owned(),
                )
            },
        )
        .ok()?;
    let entrypoint = &delivery.resource.entrypoint_path;
    std::iter::once(&artifact)
        .chain(&harnesses::catalog::with_former_heading(
            &delivery.resource,
            &artifact,
        ))
        .map(|artifact| rendered_files(artifact, entrypoint, library))
        .find(|rendered| rendered.recorded_by(receipt))
}

fn rendered_files(
    artifact: &harnesses::catalog::TargetArtifact,
    entrypoint: &str,
    library: &Files,
) -> Rendered {
    Rendered {
        files: artifact
            .files
            .iter()
            .map(|file| {
                let library_path = if !artifact.directory {
                    entrypoint.to_owned()
                } else if library.contains_key(&file.relative_path) {
                    file.relative_path.clone()
                } else {
                    file.target_relative_path.clone()
                };
                (
                    file.target_relative_path.clone(),
                    library_path,
                    FileBytes {
                        content: file.content.clone(),
                        executable: file.executable,
                        media_type: file.media_type.clone(),
                    },
                )
            })
            .collect(),
    }
}

#[derive(Clone, Debug)]
struct Rendered {
    files: Vec<(String, String, FileBytes)>,
}

impl Rendered {
    fn recorded_by(&self, receipt: &InstallationReceipt) -> bool {
        receipt.files.len() == self.files.len()
            && receipt.files.iter().all(|delivered| {
                self.files.iter().any(|(path, _, file)| {
                    *path == delivered.relative_path
                        && harnesses::fingerprint::sha256(&file.content) == delivered.digest
                        && file.executable == delivered.executable
                })
            })
    }

    fn by_library_path(&self, path: &str) -> Option<&FileBytes> {
        self.files
            .iter()
            .find(|(_, library_path, _)| library_path == path)
            .map(|(_, _, file)| file)
    }
}

/// Skips Finder's and Python's leftovers. The error says, in plain words, why it can't be read.
fn read_copy(path: &Path, resource: &Resource) -> Result<Files, String> {
    let files =
        harnesses::folder_import::read_copy(path).map_err(|_| "it can't be read".to_owned())?;
    copy_files_from_discovery(&files, path.is_file(), resource)
}

pub(super) fn check_copy_readable(
    files: &[DiscoveryFile],
    single_file: bool,
    resource: &Resource,
) -> Result<(), String> {
    copy_files_from_discovery(files, single_file, resource).map(|_| ())
}

fn copy_files_from_discovery(
    files: &[DiscoveryFile],
    single_file: bool,
    resource: &Resource,
) -> Result<Files, String> {
    let mut copy = Files::new();
    for file in files {
        let relative = if single_file {
            resource.entrypoint_path.clone()
        } else {
            file.manifest.relative_path.clone()
        };
        if is_noise(&relative) {
            continue;
        }
        let markdown = Path::new(&relative)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| matches!(extension, "md" | "mdc"));
        if markdown {
            let readable = std::str::from_utf8(&file.content)
                .is_ok_and(harnesses::capabilities::frontmatter_reads);
            if !readable {
                return Err("its frontmatter isn't valid".to_owned());
            }
        }
        copy.insert(
            relative,
            FileBytes {
                content: file.content.clone(),
                executable: file.manifest.executable,
                media_type: file.manifest.media_type.clone(),
            },
        );
    }
    Ok(copy)
}

/// Whether a file at `relative` in a copy is a leftover that is never an edit.
pub(super) fn is_noise(relative: &str) -> bool {
    harnesses::leftovers::is_leftover(Path::new(relative))
}

pub(super) fn only_noise_changed(path: &Path, receipt: &InstallationReceipt) -> bool {
    let Ok(files) = harnesses::folder_import::read_copy(path) else {
        return false;
    };
    let single_file = path.is_file();
    let files = files
        .into_iter()
        .filter(|file| !is_noise(&file.manifest.relative_path))
        .collect::<Vec<_>>();
    files.len() == receipt.files.len()
        && files.iter().all(|file| {
            receipt.files.iter().any(|delivered| {
                (single_file || delivered.relative_path == file.manifest.relative_path)
                    && delivered.executable == file.manifest.executable
                    && (delivered.digest == file.manifest.digest
                        || harnesses::fingerprint::sha256(without_carriage_returns(&file.content))
                            == delivered.digest)
            })
        })
}

fn without_carriage_returns(content: &[u8]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(content.len());
    let mut bytes = content.iter().peekable();
    while let Some(&byte) = bytes.next() {
        if byte == b'\r' && bytes.peek() == Some(&&b'\n') {
            continue;
        }
        plain.push(byte);
    }
    plain
}

fn same_file(left: &FileBytes, right: &FileBytes) -> bool {
    left.executable == right.executable
        && (left.content == right.content
            || without_carriage_returns(&left.content) == without_carriage_returns(&right.content))
}

fn copy_in_library_paths(
    copy: &Files,
    rendered: &Rendered,
    resource: &Resource,
    single_file: bool,
) -> Files {
    copy.iter()
        .map(|(path, file)| {
            let library_path = if single_file {
                resource.entrypoint_path.clone()
            } else {
                rendered
                    .files
                    .iter()
                    .find(|(delivered, _, _)| delivered == path)
                    .map_or_else(|| path.clone(), |(_, library_path, _)| library_path.clone())
            };
            (library_path, file.clone())
        })
        .collect()
}

/// The edit `copy` makes to `base`, which was delivered as `rendered`: a file the copy changed
/// is taken (merged field by field when the render held less than the Library), one it removed
/// goes, one it added comes, and what was never delivered stays. `None` when a changed file
/// can't be merged.
fn edit_of(base: &Files, rendered: &Rendered, copy: &Files, entrypoint: &str) -> Option<Files> {
    let mut edit = Files::new();
    for (path, file) in base {
        if rendered.by_library_path(path).is_none() {
            edit.insert(path.clone(), file.clone());
        }
    }
    for (_, path, delivered) in &rendered.files {
        let Some(copied) = copy.get(path) else {
            continue;
        };
        let kept = base.get(path);
        if same_file(copied, delivered) {
            if let Some(kept) = kept {
                edit.insert(path.clone(), kept.clone());
            }
            continue;
        }
        let taken = match kept {
            Some(kept) if kept.content != delivered.content && path == entrypoint => FileBytes {
                content: merge_frontmatter(
                    std::str::from_utf8(&kept.content).ok()?,
                    std::str::from_utf8(&delivered.content).ok()?,
                    std::str::from_utf8(&copied.content).ok()?,
                )?
                .into_bytes(),
                executable: copied.executable,
                media_type: kept.media_type.clone(),
            },
            Some(kept) if kept.content != delivered.content => return None,
            _ => copied.clone(),
        };
        edit.insert(path.clone(), taken);
    }
    for (path, copied) in copy {
        if rendered.by_library_path(path).is_none() {
            edit.insert(path.clone(), copied.clone());
        }
    }
    Some(edit)
}

/// The top-level entries of `text`'s header, each with all its lines, and the text after it.
/// `None` when it has a header that can't be merged: one that never closes, or that follows a
/// comment, and would be left beside a second one.
fn split_frontmatter(text: &str) -> Option<(Vec<(String, String)>, &str)> {
    let Some(span) = frontmatter_span(text) else {
        return frontmatter_span(after_leading_comments(text))
            .is_none()
            .then_some((Vec::new(), text));
    };
    let body = &text[span.body?..];
    let mut entries = Vec::<(String, String)>::new();
    for line in text[span.header].split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        let continues = bare.starts_with([' ', '\t', '-']) || bare.is_empty();
        if let (true, Some((_, entry))) = (continues, entries.last_mut()) {
            entry.push_str(line);
        } else {
            let key = bare.split_once(':').map_or(bare, |(key, _)| key).trim();
            entries.push((key.to_owned(), line.to_owned()));
        }
    }
    Some((entries, body))
}

/// Whether two documents have the same header fields and the same text after them, whatever
/// blank lines stand around that text.
fn says_the_same(left: &[u8], right: &[u8]) -> bool {
    let parts = |content| {
        let (fields, body) = split_frontmatter(std::str::from_utf8(content).ok()?)?;
        Some((fields, body.trim()))
    };
    matches!((parts(left), parts(right)), (Some(left), Some(right)) if left == right)
}

fn merge_frontmatter(library: &str, rendered: &str, copy: &str) -> Option<String> {
    let (mut fields, library_body) = split_frontmatter(library)?;
    let (rendered_fields, rendered_body) = split_frontmatter(rendered)?;
    let (copy_fields, copy_body) = split_frontmatter(copy)?;
    let value = |entries: &[(String, String)], key: &str| {
        entries
            .iter()
            .find(|(name, _)| name.as_str() == key)
            .map(|(_, entry)| entry.trim_end().to_owned())
    };
    let mut keys = Vec::<&str>::new();
    for (key, _) in rendered_fields.iter().chain(&copy_fields) {
        if !keys.contains(&key.as_str()) {
            keys.push(key);
        }
    }
    for key in keys {
        let before = value(&rendered_fields, key);
        let after = value(&copy_fields, key);
        if before == after {
            continue;
        }
        let position = fields.iter().position(|(name, _)| name.as_str() == key);
        let copied = copy_fields
            .iter()
            .find(|(name, _)| name.as_str() == key)
            .cloned();
        match (position, copied) {
            (Some(index), Some(copied)) => fields[index] = copied,
            (None, Some(copied)) => fields.push(copied),
            (Some(index), None) => {
                fields.remove(index);
            }
            (None, None) => {}
        }
    }
    let body = if without_carriage_returns(copy_body.trim_end().as_bytes())
        == without_carriage_returns(rendered_body.trim_end().as_bytes())
    {
        library_body.to_owned()
    } else {
        // A heading delivery put above the Library's text is not part of the edit.
        let edited = rendered_body
            .trim()
            .strip_suffix(library_body.trim())
            .filter(|added| !added.is_empty())
            .and_then(|added| copy_body.trim_start().strip_prefix(added))
            .unwrap_or(copy_body);
        if fields.is_empty() || edited.starts_with(['\n', '\r']) {
            edited.to_owned()
        } else {
            format!("\n{edited}")
        }
    };
    if fields.is_empty() {
        return Some(body);
    }
    let mut merged = String::from("---\n");
    for (_, entry) in &fields {
        merged.push_str(entry);
        if !entry.ends_with('\n') {
            merged.push('\n');
        }
    }
    merged.push_str("---\n");
    merged.push_str(&body);
    Some(merged)
}

fn merge_with_head(base: &Files, head: &Files, edit: &Files) -> Result<Files, Vec<String>> {
    let manifest = |files: &Files| {
        files
            .iter()
            .map(|(path, file)| resource_file(path, file))
            .collect::<Vec<_>>()
    };
    let (baseline, canonical, observed) = (manifest(base), manifest(head), manifest(edit));
    let plan = plan_three_way(ThreeWayFiles {
        baseline: &baseline,
        canonical: &canonical,
        observed: &observed,
    });
    let conflicts = plan
        .changes
        .iter()
        .filter(|change| change.classification == ThreeWayClassification::Conflict)
        .map(|change| change.relative_path.clone())
        .collect::<BTreeSet<_>>();
    if !conflicts.is_empty() {
        return Err(conflicts.into_iter().collect());
    }
    let mut merged = head.clone();
    for change in plan
        .changes
        .iter()
        .filter(|change| change.classification == ThreeWayClassification::ObservedOnly)
    {
        match (change.aspect, edit.get(&change.relative_path)) {
            (FileAspect::Content, Some(file)) => {
                merged.insert(change.relative_path.clone(), file.clone());
            }
            (FileAspect::Content, None) => {
                merged.remove(&change.relative_path);
            }
            (FileAspect::Mode, Some(file)) => {
                if let Some(merged) = merged.get_mut(&change.relative_path) {
                    merged.executable = file.executable;
                }
            }
            (FileAspect::Mode, None) => {}
        }
    }
    Ok(merged)
}

fn resource_file(path: &str, file: &FileBytes) -> ResourceFile {
    ResourceFile {
        relative_path: path.to_owned(),
        digest: harnesses::fingerprint::sha256(&file.content),
        size: file.content.len() as u64,
        media_type: file.media_type.clone(),
        executable: file.executable,
    }
}

fn copy_files(files: &Files) -> CopyFiles {
    let files = files
        .iter()
        .map(|(path, file)| DiscoveryFile {
            manifest: resource_file(path, file),
            content: file.content.clone(),
        })
        .collect::<Vec<_>>();
    let digest = harnesses::fingerprint::bundle_fingerprint(
        &files
            .iter()
            .map(|file| file.manifest.clone())
            .collect::<Vec<_>>(),
    );
    CopyFiles {
        copy_digest: digest.clone(),
        kept_digest: digest,
        files,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lossy_render_keeps_what_it_left_out() {
        let library = "---\ndescription: Review a change\nargument-hint: <pr>\n---\n\nReview it.\n";
        assert_eq!(
            merge_frontmatter(library, "Review it.\n", "Review it, then test it.\n").as_deref(),
            Some(
                "---\ndescription: Review a change\nargument-hint: <pr>\n---\n\nReview it, then test it.\n"
            )
        );
    }

    #[test]
    fn changed_keys_are_taken_and_an_unchanged_body_kept() {
        let library = "---\nname: review\ndescription: Old\nextra: kept\n---\n\nBody.\n";
        let rendered = "---\nname: review\ndescription: Old\nmodel: fast\n---\n\nBody.\n";
        let copy = "---\nname: review\ndescription: New\ntags: [a]\n---\n\nBody.\r\n";
        assert_eq!(
            merge_frontmatter(library, rendered, copy).as_deref(),
            Some("---\nname: review\ndescription: New\nextra: kept\ntags: [a]\n---\n\nBody.\n")
        );
    }

    #[test]
    fn a_header_after_blank_lines_is_merged_as_one() {
        let library = "\n---\nname: review\ndescription: Old\n---\n\nBody.\n";
        let rendered =
            "---\nname: review\ndescription: Old\ndisable-model-invocation: true\n---\n\nBody.\n";
        let copy =
            "---\nname: review\ndescription: New\ndisable-model-invocation: true\n---\n\nBody.\n";
        assert_eq!(
            merge_frontmatter(library, rendered, copy).as_deref(),
            Some("---\nname: review\ndescription: New\n---\n\nBody.\n")
        );
        // A header that can't be merged is never left beside a second one.
        for unmergeable in [
            "<!-- mine -->\n---\nname: review\ndescription: Old\n---\n\nBody.\n",
            "---\nname: review\ndescription: Old\n\nBody.\n",
        ] {
            assert_eq!(merge_frontmatter(unmergeable, rendered, copy), None);
        }
    }

    #[test]
    fn a_heading_delivery_added_is_not_taken_with_an_edit() {
        let rendered = "---\nname: review\n---\n\n# review\n\n# My way\n\nRead it.\n";
        let copy = rendered.replace("Read it.", "Read it twice.");
        assert_eq!(
            merge_frontmatter("# My way\n\nRead it.\n", rendered, &copy).as_deref(),
            Some("# My way\n\nRead it twice.\n")
        );
    }

    #[test]
    fn leftovers_are_never_an_edit() {
        assert!(is_noise(".DS_Store"));
        assert!(is_noise("scripts/__pycache__/run.cpython-312.pyc"));
        assert!(!is_noise("scripts/run.py"));
    }
}
