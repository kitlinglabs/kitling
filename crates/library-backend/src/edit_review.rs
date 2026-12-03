//! Reviews the edits made in harness folders to copies Kitling delivered of one Resource
//! (docs/library-control-plan.md, Phase 5): each copy's edit as the Library would keep it, and
//! whether the edits are taken in on their own or which question each one asks.
//!
//! A copy's edit is read against the version its receipt delivered: the head or an earlier
//! version, rendered for its harness as delivery wrote it, or delivered file for file. Where the
//! render holds less than the Library (a Codex prompt has no description, a skill's `evals/`
//! are never delivered) the edit is merged: what the copy changed is taken, what it can't hold
//! is kept. An edit to an earlier version is merged with what the head changed since, file by
//! file (`domain::three_way`); both changing one file asks. Copies edited differently ask, as
//! do a copy in a Project this Mac doesn't trust, any edit while agents may not change the
//! Library, and a copy that can't be read. Finder's `.DS_Store`, `__pycache__/` and line
//! endings are never an edit.

use super::{SqliteLibraryBackend, taken_instruction::CopyFiles};
use domain::{
    discovery::DiscoveryFile,
    harness::HarnessId,
    installation::{HarnessTarget, InstallationReceipt},
    library::Project,
    resource::{Resource, ResourceFile},
    revision::{ResourceRevision, RevisionOrigin},
    three_way::{FileAspect, ThreeWayClassification, ThreeWayFiles, plan_three_way},
};
use engine::canonical_bundle::{CanonicalBundle, CanonicalBundleFile};
use engine::read_models::TakenCopyReason;
use engine::target_application::DeliveryBundle;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// How many recent versions an edited copy's receipt is looked for in.
const DELIVERED_VERSIONS_SEARCHED: usize = 20;

/// One file's bytes and mode.
#[derive(Clone, Debug, Eq, PartialEq)]
struct FileBytes {
    content: Vec<u8>,
    executable: bool,
    media_type: String,
}

/// Files by their path in the Library (or, for a copy, the path the Library would keep).
type Files = BTreeMap<String, FileBytes>;

/// What became of the edits to one Resource's copies.
#[derive(Debug, Default)]
pub(super) struct EditReview {
    /// The edit to take in as the new head, and the copy it came from, when every copy that
    /// can be taken in holds the same one.
    pub(super) adopt: Option<(InstallationReceipt, CopyFiles)>,
    /// The copies whose edit asks, with the question.
    pub(super) asks: Vec<(InstallationReceipt, TakenCopyReason)>,
}

impl EditReview {
    /// The question the copy `receipt` names asks, if it asks one.
    pub(super) fn question(&self, receipt: &InstallationReceipt) -> Option<&TakenCopyReason> {
        self.asks
            .iter()
            .find(|(asked, _)| asked.id == receipt.id)
            .map(|(_, reason)| reason)
    }
}

/// What the review knows of the Library besides the copies.
pub(super) struct ReviewContext<'a> {
    pub(super) targets: &'a [HarnessTarget],
    pub(super) projects: &'a [Project],
    /// The Projects this Mac trusts.
    pub(super) trusted: &'a BTreeSet<String>,
    /// A Project that withholds the Resource until it is trusted.
    pub(super) withheld_by: Option<&'a str>,
    /// One of the Resource's tracked copies is the user's own, so no edit is taken in alone.
    pub(super) own_copy: bool,
    /// Targets a harness plugin already provides the Resource to: an edit there is never taken
    /// in on its own.
    pub(super) plugin_provided: &'a [engine::read_models::PluginProvidedTarget],
}

impl SqliteLibraryBackend {
    /// Reviews the edited copies `receipts` of `resource` (its head as `context` reads it).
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
            asks: reviewed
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
            review.adopt = Some(((*first).clone(), (*edit).clone()));
            return review;
        }
        for (receipt, edit) in &edits {
            let mut others = edits
                .iter()
                .filter(|(_, other)| other.kept_digest != edit.kept_digest)
                .map(|(other, _)| other.harness)
                .collect::<Vec<HarnessId>>();
            others.dedup();
            review.asks.push((
                (*receipt).clone(),
                TakenCopyReason::EditedDifferently { others },
            ));
        }
        review
    }

    /// The edit Use the copy's version records for the copy `receipt` names: its edit against
    /// the version it was delivered from, or `None` when it can't be read that way.
    pub(super) fn copy_edit(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        targets: &[HarnessTarget],
    ) -> Option<CopyFiles> {
        let target = targets
            .iter()
            .find(|target| target.id == receipt.target_id)?;
        let path = Path::new(&receipt.artifact_root);
        let single_file = path.is_file();
        let copy = read_copy(path, resource).ok()?;
        let (_, _, edit) =
            self.edit_from_delivery(resource, receipt, target, &copy, single_file)?;
        Some(copy_files(&edit))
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

    fn review_copy(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        context: &ReviewContext<'_>,
        agent_writes: bool,
    ) -> Result<CopyFiles, TakenCopyReason> {
        let target = context
            .targets
            .iter()
            .find(|target| target.id == receipt.target_id)
            .ok_or(TakenCopyReason::OwnEdits)?;
        // A copy at a Target a harness plugin provides is the user's to keep: Kitling never
        // takes it in.
        if context
            .plugin_provided
            .iter()
            .any(|provided| provided.target_id == receipt.target_id)
        {
            return Err(TakenCopyReason::OwnEdits);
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
            return Err(TakenCopyReason::UntrustedProject {
                project_id: project_id.to_owned(),
                project,
            });
        }
        let path = Path::new(&receipt.artifact_root);
        let single_file = path.is_file();
        // Check readability (D7) before `!agent_writes` and linked-alias/own-copy checks so an
        // unreadable copy with invalid frontmatter is never auto-synced and always surfaces as
        // `Unreadable`, while untrusted projects above are rejected before any bytes are read (D6).
        let copy = read_copy(path, resource).map_err(TakenCopyReason::Unreadable)?;
        if !agent_writes {
            return Err(TakenCopyReason::AgentWritesOff);
        }
        if receipt.linked_alias.is_some() || context.own_copy {
            return Err(TakenCopyReason::OwnEdits);
        }
        self.edit_against_delivery(resource, receipt, target, &copy, single_file)
    }

    /// `copy`'s edit against the version `receipt` delivered at `target`, merged with what the
    /// head changed since.
    fn edit_against_delivery(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        copy: &Files,
        single_file: bool,
    ) -> Result<CopyFiles, TakenCopyReason> {
        let (base, head, edit) = self
            .edit_from_delivery(resource, receipt, target, copy, single_file)
            .ok_or(TakenCopyReason::OwnEdits)?;
        let merged = if base == head {
            edit
        } else {
            merge_with_head(&base, &head, &edit).map_err(|files| {
                TakenCopyReason::ChangedOnBothSides {
                    files,
                    update: self.update_source(resource),
                }
            })?
        };
        Ok(copy_files(&merged))
    }

    /// `(base, head, edit)` for `copy` against the version `receipt` delivered at `target`.
    fn edit_from_delivery(
        &self,
        resource: &Resource,
        receipt: &InstallationReceipt,
        target: &HarnessTarget,
        copy: &Files,
        single_file: bool,
    ) -> Option<(Files, Files, Files)> {
        let head = storage::load_resource_files(&self.data_root, resource)
            .map(|bundle| {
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
                    .collect::<Files>()
            })
            .ok()?;
        let (base, rendered) = self
            .delivered_head(resource, receipt, target, &head)
            .or_else(|| self.delivered_version(resource, receipt, target))?;
        let copy = copy_in_library_paths(copy, &rendered, resource, single_file);
        let edit = edit_of(&base, &rendered, &copy, &resource.entrypoint_path)?;
        Some((base, head, edit))
    }

    /// The head as Library files and as delivery rendered it at `target`, when `receipt`
    /// recorded exactly that render.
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
        render_at(&delivery, target, head)
            .filter(|rendered| rendered.recorded_by(receipt))
            .map(|rendered| (head.clone(), rendered))
    }

    /// An earlier version `receipt` delivered, and its files as delivered: one whose files the
    /// receipt recorded verbatim, or whose render for `target` (with the harness's own keys,
    /// such as invocation fields) is what the receipt recorded.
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
            render_at(&delivery, target, &files)
                .filter(|rendered| rendered.recorded_by(receipt))
                .map(|rendered| (files, rendered))
        })
    }

    /// The upstream source the head was received from, when it is an update.
    fn update_source(&self, resource: &Resource) -> Option<String> {
        let head = self
            .with_index_store(|store| store.resource_head(&resource.id))
            .ok()??;
        match self
            .with_index_store(|store| store.revision_origin(&head.revision_id))
            .ok()??
        {
            RevisionOrigin::ReceivedFromUpstream { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// `delivery` rendered for `target`, each file by its path in the copy and in the Library
/// (`library` holds the version's Library files).
fn render_at(
    delivery: &DeliveryBundle,
    target: &HarnessTarget,
    library: &Files,
) -> Option<Rendered> {
    let artifact = harnesses::catalog::render(&delivery.resource, &delivery.bundle, target).ok()?;
    let entrypoint = &delivery.resource.entrypoint_path;
    Some(Rendered {
        files: artifact
            .files
            .iter()
            .map(|file| {
                let library_path = if !artifact.directory {
                    entrypoint.clone()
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
    })
}

/// The files delivery wrote: each by its path in the copy, its path in the Library, and its
/// bytes.
#[derive(Clone, Debug)]
struct Rendered {
    files: Vec<(String, String, FileBytes)>,
}

impl Rendered {
    /// Whether `receipt` recorded exactly these files.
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

/// Reads the copy at `path` without Finder's and Python's leftovers: its files by their path
/// in the copy (a single-file copy by the Resource's entrypoint). Why it can't be read, in
/// plain words, when a Markdown file's frontmatter is not valid or the copy can't be read.
fn read_copy(path: &Path, resource: &Resource) -> Result<Files, String> {
    let files =
        harnesses::folder_import::read_copy(path).map_err(|_| "it can't be read".to_owned())?;
    copy_files_from_discovery(&files, path.is_file(), resource)
}

/// Validates that raw copy files already read from disk are readable (valid UTF-8 and valid
/// Markdown frontmatter) before automatic sync saves and overwrites them (D7).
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

/// Whether a file at `relative` in a copy is a leftover that is never an edit: Finder's
/// `.DS_Store` and Python's `__pycache__/`.
pub(super) fn is_noise(relative: &str) -> bool {
    Path::new(relative).components().any(|component| {
        matches!(
            component.as_os_str().to_str(),
            Some(".DS_Store" | "__pycache__")
        )
    })
}

/// Whether the copy at `path` differs from what `receipt` recorded only by leftovers and line
/// endings: no edit at all.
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

/// `content` with every `\r\n` read as `\n`.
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

/// Whether two files hold the same text apart from line endings, and the same mode.
fn same_file(left: &FileBytes, right: &FileBytes) -> bool {
    left.executable == right.executable
        && (left.content == right.content
            || without_carriage_returns(&left.content) == without_carriage_returns(&right.content))
}

/// `copy` with its files at the paths the Library keeps them: a delivered file at its Library
/// path, anything the copy added where it is.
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
                )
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

/// The `---` frontmatter of a Markdown file as top-level entries (a key's line and the lines
/// that continue it), and its body exactly as written.
fn split_frontmatter(text: &str) -> (Vec<(String, String)>, &str) {
    let rest = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(after_open) = rest
        .strip_prefix("---\n")
        .or_else(|| rest.strip_prefix("---\r\n"))
    else {
        return (Vec::new(), text);
    };
    let mut entries = Vec::<(String, String)>::new();
    let mut offset = 0;
    for line in after_open.split_inclusive('\n') {
        offset += line.len();
        let bare = line.trim_end_matches(['\n', '\r']);
        if bare == "---" {
            return (entries, &after_open[offset..]);
        }
        let continues = bare.starts_with([' ', '\t', '-']) || bare.is_empty();
        if let (true, Some((_, entry))) = (continues, entries.last_mut()) {
            entry.push_str(line);
        } else {
            let key = bare.split_once(':').map_or(bare, |(key, _)| key).trim();
            entries.push((key.to_owned(), line.to_owned()));
        }
    }
    (Vec::new(), text)
}

/// `library` with what `copy` changed from `rendered` taken in: each frontmatter key the copy
/// added, changed or removed, and the body when the copy changed it. Keys the render left out
/// (a Codex prompt's description) are kept.
fn merge_frontmatter(library: &str, rendered: &str, copy: &str) -> String {
    let (mut fields, library_body) = split_frontmatter(library);
    let (rendered_fields, rendered_body) = split_frontmatter(rendered);
    let (copy_fields, copy_body) = split_frontmatter(copy);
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
    } else if fields.is_empty() || copy_body.starts_with(['\n', '\r']) {
        copy_body.to_owned()
    } else {
        format!("\n{copy_body}")
    };
    if fields.is_empty() {
        return body;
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
    merged
}

/// `edit` (made to `base`) merged with what `head` changed from `base`, file by file. The paths
/// both changed when they conflict.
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

/// `files` as a copy's files the Library records.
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

    /// A Codex prompt holds only the body: an edit to it takes the body and keeps the
    /// Library's description and every other key.
    #[test]
    fn a_lossy_render_keeps_what_it_left_out() {
        let library = "---\ndescription: Review a change\nargument-hint: <pr>\n---\n\nReview it.\n";
        assert_eq!(
            merge_frontmatter(library, "Review it.\n", "Review it, then test it.\n"),
            "---\ndescription: Review a change\nargument-hint: <pr>\n---\n\nReview it, then test it.\n"
        );
    }

    /// A key the copy changed, added or removed is taken; the body the copy left is kept.
    #[test]
    fn changed_keys_are_taken_and_an_unchanged_body_kept() {
        let library = "---\nname: review\ndescription: Old\nextra: kept\n---\n\nBody.\n";
        let rendered = "---\nname: review\ndescription: Old\nmodel: fast\n---\n\nBody.\n";
        let copy = "---\nname: review\ndescription: New\ntags: [a]\n---\n\nBody.\r\n";
        assert_eq!(
            merge_frontmatter(library, rendered, copy),
            "---\nname: review\ndescription: New\nextra: kept\ntags: [a]\n---\n\nBody.\n"
        );
    }

    #[test]
    fn leftovers_are_never_an_edit() {
        assert!(is_noise(".DS_Store"));
        assert!(is_noise("scripts/__pycache__/run.cpython-312.pyc"));
        assert!(!is_noise("scripts/run.py"));
    }
}
