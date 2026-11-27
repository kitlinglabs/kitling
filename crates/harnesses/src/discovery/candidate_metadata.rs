//! Candidate reading and metadata derivation (frontmatter, invocation defaults, media types).

use super::DiscoveryReuse;
use super::bundle::read_bundle;
use super::scan::ScanOrigin;
use crate::spec::spec;
use crate::{
    error::{HarnessError, Result},
    fingerprint::{bundle_fingerprint, sha256},
};
use domain::{
    discovery::{
        DeclaredMetadata, DiscoveredResource, DiscoveryCandidate, DiscoveryDiagnostic,
        DiscoveryFile, DiscoveryLocation, DiscoveryStatus, MetadataRepair,
    },
    harness::HarnessId,
    resource::{InvocationPolicy, InvocationSetting, RepresentationFormat, ResourceKind, slugify},
    skill_frontmatter::frontmatter_value,
};
use std::path::Path;

#[allow(clippy::too_many_lines)]
pub(super) fn read_candidate(
    reuse: &mut DiscoveryReuse<'_>,
    bundle_root: &Path,
    entrypoint: &Path,
    origin: ScanOrigin<'_>,
    kind: ResourceKind,
    format: RepresentationFormat,
    diagnostics: &mut Vec<DiscoveryDiagnostic>,
) -> Result<Option<DiscoveryCandidate>> {
    let ScanOrigin {
        harness,
        scope,
        project_id,
        ..
    } = origin;
    if let Some(candidate) = reuse.candidate(bundle_root, &origin, format) {
        return Ok(Some(candidate));
    }
    let diagnostics_start = diagnostics.len();
    let files = read_bundle(bundle_root, diagnostics)?;
    reuse.bundles_read += 1;
    reuse.accepted_bytes += files.iter().map(|file| file.content.len()).sum::<usize>();
    if files.is_empty() {
        return Ok(None);
    }
    let mut bundle_diagnostics = diagnostics[diagnostics_start..]
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let manifest = files
        .iter()
        .map(|file| file.manifest.clone())
        .collect::<Vec<_>>();
    let fingerprint = bundle_fingerprint(&manifest);
    let entrypoint_path = if bundle_root.is_file() {
        entrypoint
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| HarnessError::UnsafeRelativePath(entrypoint.display().to_string()))?
            .to_owned()
    } else {
        entrypoint
            .strip_prefix(bundle_root)
            .map_err(|_| HarnessError::PathEscapesRoot {
                root: bundle_root.to_path_buf(),
                path: entrypoint.to_path_buf(),
            })?
            .to_string_lossy()
            .into_owned()
    };
    // Case-insensitive filesystems can resolve SKILL.md to a differently cased filename.
    // Keep the exact name read into the verified manifest rather than manufacturing a path.
    let entrypoint_path =
        if kind == ResourceKind::Skill && entrypoint_path.eq_ignore_ascii_case("SKILL.md") {
            files
                .iter()
                .find(|file| file.manifest.relative_path == entrypoint_path)
                .or_else(|| {
                    files
                        .iter()
                        .find(|file| file.manifest.relative_path.eq_ignore_ascii_case("SKILL.md"))
                })
                .map_or(entrypoint_path, |file| file.manifest.relative_path.clone())
        } else {
            entrypoint_path
        };
    let entrypoint_bytes = files
        .iter()
        .find(|file| file.manifest.relative_path == entrypoint_path)
        .map(|file| file.content.as_slice());
    if entrypoint_bytes.is_none() {
        bundle_diagnostics
            .push("Skipped bundle because its entrypoint could not be read".to_owned());
    }
    let CandidateMetadata {
        name,
        description,
        valid,
        metadata_repair,
        invocation_policy,
        ..
    } = metadata_for(
        kind,
        format,
        harness,
        &files,
        entrypoint_bytes.unwrap_or_default(),
    );
    let fallback = if matches!(kind, ResourceKind::Agent | ResourceKind::Command) {
        bundle_root.file_stem().or_else(|| entrypoint.file_stem())
    } else {
        bundle_root.file_name().or_else(|| entrypoint.file_stem())
    }
    .and_then(|value| value.to_str())
    .unwrap_or("discovered-resource");
    let name = name.unwrap_or_else(|| fallback.to_owned());
    let slug = slugify(&name).to_string();
    let real_path = bundle_root
        .canonicalize()
        .unwrap_or_else(|_| bundle_root.to_path_buf());
    let logical_path = bundle_root.to_string_lossy().into_owned();
    let location = DiscoveryLocation {
        harness: harness as HarnessId,
        scope,
        project_id: project_id.map(ToOwned::to_owned),
        logical_path,
        real_path: real_path.to_string_lossy().into_owned(),
        relative_path: (kind == ResourceKind::Instruction).then(|| {
            entrypoint
                .file_name()
                .and_then(|name| name.to_str())
                .map_or_else(|| "AGENTS.md".to_owned(), ToOwned::to_owned)
        }),
        format,
        fingerprint: fingerprint.clone(),
        // Decided for the whole Project once its scan ends (`classify_project_ownership`).
        ownership: domain::resource::SourceOwnership::Uncommitted,
    };
    let status = if !valid && metadata_repair.is_none() {
        DiscoveryStatus::Invalid
    } else if !bundle_diagnostics.is_empty() {
        DiscoveryStatus::Blocked
    } else {
        DiscoveryStatus::New
    };
    let mut diagnostics_for_item = bundle_diagnostics;
    if !valid && metadata_repair.is_none() {
        diagnostics_for_item.push("Required native metadata is missing or invalid.".to_owned());
    }
    let id = format!(
        "{}:{}",
        spec(harness).wire_id(),
        sha256(real_path.to_string_lossy().as_bytes())
    );
    Ok(Some(DiscoveryCandidate {
        item: DiscoveredResource {
            id,
            name,
            slug,
            description: description.unwrap_or_else(|| {
                if format == RepresentationFormat::CodexAgentToml {
                    String::new()
                } else {
                    body_description(&String::from_utf8_lossy(
                        entrypoint_bytes.unwrap_or_default(),
                    ))
                }
            }),
            kind,
            entrypoint_path,
            fingerprint,
            status,
            files: manifest,
            locations: vec![location],
            diagnostics: diagnostics_for_item,
            linked_resource_id: None,
        },
        files: files.into(),
        metadata_repair,
        invocation_policy,
    }))
}

/// What `candidate`'s own entrypoint states about its Resource, read as discovery reads it at
/// the candidate's first location; nothing for a candidate with no location.
#[must_use]
pub fn declared_metadata(candidate: &DiscoveryCandidate) -> DeclaredMetadata {
    let item = &candidate.item;
    let Some(location) = item.locations.first() else {
        return DeclaredMetadata::default();
    };
    let entrypoint = candidate
        .files
        .iter()
        .find(|file| file.manifest.relative_path == item.entrypoint_path)
        .map_or(&[][..], |file| file.content.as_slice());
    metadata_for(
        item.kind,
        location.format,
        location.harness,
        &candidate.files,
        entrypoint,
    )
    .declared
}

/// The rest of `text` after a BOM, leading whitespace and any complete leading HTML comments:
/// where a frontmatter header must start to be read. An unterminated comment stops the skip.
pub(crate) fn after_leading_comments(text: &str) -> &str {
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    while let Some(comment) = rest.strip_prefix("<!--") {
        let Some(end) = comment.find("-->") else {
            break;
        };
        rest = comment[end + 3..].trim_start();
    }
    rest
}

/// A leading frontmatter block, found where discovery reads one: after a BOM, whitespace and
/// complete leading HTML comments ([`after_leading_comments`]), an opening `---` line, up to the
/// next `---` line. The one frontmatter boundary discovery and delivery read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Frontmatter<'a> {
    /// The header lines between the markers (to the end of the text when it is never closed).
    pub(crate) header: &'a str,
    /// The text after the closing marker; `None` when the block is never closed.
    pub(crate) body: Option<&'a str>,
}

/// The leading frontmatter of `text`, if it opens with one.
pub(crate) fn split_frontmatter(text: &str) -> Option<Frontmatter<'_>> {
    let rest = after_leading_comments(text);
    let (open, rest) = rest.split_once('\n').unwrap_or((rest, ""));
    if open.trim() != "---" {
        return None;
    }
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim() == "---" {
            return Some(Frontmatter {
                header: &rest[..offset],
                body: Some(&rest[offset + line.len()..]),
            });
        }
        offset += line.len();
    }
    Some(Frontmatter {
        header: rest,
        body: None,
    })
}

/// What a candidate's entrypoint declares about it.
#[derive(Clone, Debug, Default)]
pub(crate) struct CandidateMetadata {
    pub(crate) name: Option<String>,
    pub(crate) description: Option<String>,
    /// Whether the required native metadata is present and readable.
    pub(crate) valid: bool,
    pub(crate) metadata_repair: Option<MetadataRepair>,
    pub(crate) invocation_policy: InvocationPolicy,
    /// What the entrypoint states itself, before any default or derivation fills it in.
    pub(crate) declared: DeclaredMetadata,
}

pub(crate) fn metadata_for(
    kind: ResourceKind,
    format: RepresentationFormat,
    harness: HarnessId,
    files: &[DiscoveryFile],
    content: &[u8],
) -> CandidateMetadata {
    let Ok(text) = std::str::from_utf8(content) else {
        return CandidateMetadata::default();
    };
    if format == RepresentationFormat::CodexAgentToml {
        return codex_agent_metadata(text);
    }
    let frontmatter = split_frontmatter(text);
    let mut invocation_policy = InvocationPolicy {
        allow_model_invocation: default_model_invocation(harness, kind, files),
        ..InvocationPolicy::default()
    };
    if kind == ResourceKind::Skill && frontmatter.is_none() {
        return CandidateMetadata {
            valid: true,
            invocation_policy,
            ..CandidateMetadata::default()
        };
    }
    let mut name = None;
    let mut description = None;
    let mut declares_policy = false;
    let mut lines = frontmatter
        .map_or("", |frontmatter| frontmatter.header)
        .lines()
        .peekable();
    while let Some(line) = lines.next() {
        if let Some(value) = line.strip_prefix("name:") {
            name = Some(frontmatter_value(value, &mut lines));
        } else if let Some(value) = line.strip_prefix("description:") {
            description = Some(frontmatter_value(value, &mut lines));
        } else if let Some(value) = line.strip_prefix("disable-model-invocation:") {
            declares_policy |= matches!(value.trim(), "true" | "false");
            invocation_policy.allow_model_invocation = match value.trim() {
                "true" => false,
                "false" => true,
                _ => invocation_policy.allow_model_invocation,
            };
        } else if let Some(value) = line.strip_prefix("user-invocable:") {
            declares_policy |= matches!(value.trim(), "true" | "false");
            invocation_policy.user = match value.trim() {
                "true" => InvocationSetting::Allow,
                "false" => InvocationSetting::Deny,
                _ => InvocationSetting::Inherit,
            };
        } else if let Some(value) = line.strip_prefix("autoinvoke:") {
            declares_policy |= matches!(value.trim(), "true" | "false");
            invocation_policy.allow_model_invocation = match value.trim() {
                "true" => true,
                "false" => false,
                _ => invocation_policy.allow_model_invocation,
            };
        }
    }
    let valid = match kind {
        ResourceKind::Skill => {
            name.as_ref().is_some_and(|value| !value.is_empty())
                && description.as_ref().is_some_and(|value| !value.is_empty())
        }
        ResourceKind::Agent | ResourceKind::Command | ResourceKind::Instruction => true,
    };
    let declared = DeclaredMetadata {
        description: description
            .as_deref()
            .is_some_and(|value| !value.is_empty()),
        invocation_policy: declares_policy && kind != ResourceKind::Instruction,
    };
    let metadata_repair = (kind == ResourceKind::Skill)
        .then(|| name.as_deref().filter(|value| !value.is_empty()))
        .flatten()
        .filter(|_| description.as_deref().is_none_or(str::is_empty))
        .map(|name| MetadataRepair::MissingDescription {
            suggested_description: suggested_skill_description(harness, text, name),
        });
    let description = description.or_else(|| {
        metadata_repair.as_ref().map(|repair| match repair {
            MetadataRepair::MissingDescription {
                suggested_description,
            } => suggested_description.clone(),
        })
    });
    if kind == ResourceKind::Instruction {
        invocation_policy = InvocationPolicy::default();
    }
    CandidateMetadata {
        name,
        description,
        valid,
        metadata_repair,
        invocation_policy,
        declared,
    }
}

/// A Codex agent's top-level `name` and `description`, and whether it may be invoked implicitly.
fn codex_agent_metadata(text: &str) -> CandidateMetadata {
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        return CandidateMetadata::default();
    };
    let field = |key: &str| {
        value
            .get(key)
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
    };
    let (name, description) = (field("name"), field("description"));
    let declared_policy = value
        .get("policy")
        .and_then(|policy| policy.get("allow_implicit_invocation"))
        .and_then(toml::Value::as_bool);
    CandidateMetadata {
        valid: name.is_some() && description.is_some(),
        declared: DeclaredMetadata {
            description: description
                .as_deref()
                .is_some_and(|value| !value.is_empty()),
            invocation_policy: declared_policy.is_some(),
        },
        name,
        description,
        metadata_repair: None,
        invocation_policy: InvocationPolicy {
            allow_model_invocation: declared_policy.unwrap_or(true),
            ..InvocationPolicy::default()
        },
    }
}

pub(super) fn default_model_invocation(
    harness: HarnessId,
    kind: ResourceKind,
    files: &[DiscoveryFile],
) -> bool {
    match kind {
        ResourceKind::Skill => spec(harness).default_skill_model_invocation(files),
        ResourceKind::Command => spec(harness).default_command_model_invocation(),
        ResourceKind::Agent | ResourceKind::Instruction => false,
    }
}

/// Suggests a description for a Skill whose native metadata omits one, naming the Harness that
/// actually owns the source.
pub(super) fn suggested_skill_description(harness: HarnessId, content: &str, name: &str) -> String {
    let harness_name = crate::spec::display_name(harness);
    let body = split_frontmatter(content).and_then(|frontmatter| frontmatter.body);
    for line in body.unwrap_or_default().lines() {
        let heading = line.trim_start_matches('#').trim();
        if !heading.is_empty() && line.trim_start().starts_with('#') {
            return format!("Internal {harness_name} skill for {heading}. Invoke explicitly.");
        }
    }
    format!("Internal {harness_name} skill {name}. Invoke explicitly.")
}

/// Fallback length for a body-derived description when no harness declares a limit.
const DEFAULT_DESCRIPTION_CHARS: usize = 1_024;

/// Derives a description from a Markdown body that declares none.
///
/// The description is the body's first paragraph of prose (after frontmatter, HTML comments
/// and headings), collapsed to one line and cut on a word boundary to the shortest harness
/// description limit. Empty when the body has no prose.
#[must_use]
pub fn body_description(content: &str) -> String {
    let body = split_frontmatter(content).map_or_else(
        || content.trim_start_matches('\u{feff}'),
        |frontmatter| frontmatter.body.unwrap_or_default(),
    );
    let lines = body.lines();
    let mut paragraph = Vec::new();
    let mut in_comment = false;
    for line in lines {
        let line = line.trim();
        if in_comment || line.starts_with("<!--") {
            in_comment = !line.contains("-->");
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            if paragraph.is_empty() {
                continue;
            }
            break;
        }
        paragraph.push(line);
    }
    let collapsed = paragraph
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let limit = crate::trust_flags::skill_description_limit().unwrap_or(DEFAULT_DESCRIPTION_CHARS);
    truncate_on_word(&collapsed, limit)
}

fn truncate_on_word(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let keep = text
        .char_indices()
        .nth(limit.saturating_sub(1))
        .map_or(text.len(), |(index, _)| index);
    let head = &text[..keep];
    let head = if text[keep..].starts_with(' ') {
        head
    } else {
        head.rsplit_once(' ').map_or(head, |(words, _)| words)
    };
    format!("{}…", head.trim_end())
}

/// Returns what a harness lists at session start for one rendered Skill, Agent or Command: the
/// rendered primary file's `name` and `description` values, one per line.
///
/// A `.toml` primary (a Codex agent) is read by its top-level keys; any other primary by its
/// leading frontmatter, decoded as discovery decodes it. `None` when the file declares neither
/// value, so the caller records the listing as unknown rather than empty.
#[must_use]
pub fn rendered_listing_text(primary_relative_path: &str, content: &str) -> Option<String> {
    let (name, description) = if Path::new(primary_relative_path)
        .extension()
        .is_some_and(|extension| extension == "toml")
    {
        let value = toml::from_str::<toml::Value>(content).ok()?;
        let field = |key: &str| {
            value
                .get(key)
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        };
        (field("name"), field("description"))
    } else {
        let frontmatter = split_frontmatter(content)?;
        let mut name = None;
        let mut description = None;
        let mut lines = frontmatter.header.lines().peekable();
        while let Some(line) = lines.next() {
            if let Some(value) = line.strip_prefix("name:") {
                name = Some(frontmatter_value(value, &mut lines));
            } else if let Some(value) = line.strip_prefix("description:") {
                description = Some(frontmatter_value(value, &mut lines));
            }
        }
        (name, description)
    };
    let values = <[Option<String>; 2]>::from((name, description))
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    (!values.is_empty()).then(|| values.join("\n"))
}

pub(crate) fn media_type(path: &Path) -> String {
    match path.extension().and_then(|value| value.to_str()) {
        Some("md") => "text/markdown".into(),
        Some("toml") => "application/toml".into(),
        Some("json") => "application/json".into(),
        _ => "text/plain".into(),
    }
}
