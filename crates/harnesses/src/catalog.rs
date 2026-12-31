use std::collections::BTreeMap;
use std::path::Path;

use domain::{
    harness::HarnessId,
    installation::HarnessTarget,
    resource::{Compatibility, InvocationSetting, Resource, ResourceKind},
    skill_frontmatter::{
        frontmatter_field_present, set_frontmatter_field, split_skill_frontmatter, yaml_scalar,
    },
};
use engine::canonical_bundle::CanonicalBundle;

use crate::error::{HarnessError, Result};
use crate::spec::spec;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetArtifactFile {
    pub relative_path: String,
    pub target_relative_path: String,
    pub content: Vec<u8>,
    pub executable: bool,
    pub media_type: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetArtifact {
    pub root_path: String,
    pub artifact_relative_path: String,
    /// Target-relative path of the file containing the primary instructions.
    ///
    /// This is emitted by the Harness spec because a resource's canonical entrypoint path is not
    /// necessarily the path of the generated native file (for example, an agent TOML or a
    /// command mapped to a skill directory).
    pub primary_relative_path: String,
    pub directory: bool,
    pub compatibility: Compatibility,
    pub note: String,
    pub files: Vec<TargetArtifactFile>,
}

impl TargetArtifact {
    /// Whether this folder is the Library's own files, nothing added, changed or left out.
    pub(crate) fn holds_exactly(&self, bundle: &CanonicalBundle) -> bool {
        self.directory
            && self.files.len() == bundle.files().len()
            && self.files.iter().all(|file| {
                bundle.files().iter().any(|canonical| {
                    (
                        &canonical.relative_path,
                        canonical.executable,
                        &canonical.content,
                    ) == (&file.target_relative_path, file.executable, &file.content)
                })
            })
    }
}

/// A Skill's `SKILL.md` as delivery writes it, before any harness's invocation fields.
///
/// The entrypoint, with the `name` (slug) and `description` frontmatter added when missing.
/// The invocation fields never change `name` or `description`, so this is what every harness
/// lists.
#[must_use]
pub fn skill_document(resource: &Resource) -> String {
    framed_skill_document(resource, true)
}

fn framed_skill_document(resource: &Resource, heading: bool) -> String {
    if let Some((mut header, body)) = split_skill_frontmatter(&resource.entrypoint_content) {
        let has_name = frontmatter_field_present(&header, "name");
        let has_description = frontmatter_field_present(&header, "description");
        if !has_name {
            set_frontmatter_field(&mut header, "name", Some(&yaml_scalar(&resource.slug)));
        }
        if !has_description {
            set_frontmatter_field(
                &mut header,
                "description",
                Some(&yaml_scalar(&resource.description)),
            );
        }
        if has_name && has_description {
            return resource.entrypoint_content.clone();
        }
        return format!("---\n{}\n---\n\n{}\n", header.join("\n"), body.trim());
    }
    let header = format!(
        "---\nname: {}\ndescription: {}\n---\n\n",
        yaml_scalar(&resource.slug),
        yaml_scalar(&resource.description),
    );
    let body = resource.entrypoint_content.trim();
    if !heading || opens_with_heading(&resource.entrypoint_content) {
        format!("{header}{body}\n")
    } else if body.is_empty() {
        format!("{header}# {}\n", resource.name)
    } else {
        format!("{header}# {}\n\n{body}\n", resource.name)
    }
}

/// Whether the first line of `body` with anything on it is a top-level ATX heading, whatever it
/// says: a Skill that brings its own gets no other from Kitling.
fn opens_with_heading(body: &str) -> bool {
    let Some(line) = body.lines().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    let heading = line.trim_start_matches(' ');
    line.len() - heading.len() <= 3
        && heading
            .strip_prefix('#')
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
}

/// What `rendered` was before Kitling left a Skill's own heading alone: with the Skill's name as
/// another heading above it. `None` when that Skill never got one, so the copy is the same.
///
/// A copy that holds this is Kitling's, unedited.
#[must_use]
pub fn with_former_heading(
    resource: &Resource,
    rendered: &TargetArtifact,
) -> Option<TargetArtifact> {
    let content = &resource.entrypoint_content;
    if resource.kind != ResourceKind::Skill
        || split_skill_frontmatter(content).is_some()
        || !opens_with_heading(content)
        || content
            .trim()
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("# "))
            .is_some_and(|title| title.trim() == resource.name.trim())
    {
        return None;
    }
    let mut former = rendered.clone();
    let entrypoint = former
        .files
        .iter_mut()
        .find(|file| file.target_relative_path == rendered.primary_relative_path)?;
    let (header, body) = split_skill_frontmatter(std::str::from_utf8(&entrypoint.content).ok()?)?;
    entrypoint.content = format!(
        "---\n{}\n---\n\n# {}\n\n{}\n",
        header.join("\n"),
        resource.name,
        body.trim()
    )
    .into_bytes();
    Some(former)
}

/// Counts up whenever delivery writes other bytes for the same Resource than it did, so what was
/// found in sync before is looked at again.
pub const RENDERING: u32 = 2;

fn policy_document(resource: &Resource, harness: HarnessId, document: String) -> String {
    let fields = spec(harness).invocation_policy_fields(resource.invocation_policy);
    if fields.is_empty() {
        return document;
    }
    let (header, body) =
        split_skill_frontmatter(&document).unwrap_or_else(|| (Vec::new(), document.clone()));
    let mut updated = header.clone();
    for field in fields {
        set_frontmatter_field(&mut updated, field.name, field.value);
    }
    if updated == header || updated.is_empty() {
        return document;
    }
    format!("---\n{}\n---\n\n{}\n", updated.join("\n"), body.trim())
}

fn command_as_skill_document(resource: &Resource, harness: HarnessId) -> String {
    let mut document = framed_skill_document(resource, false);
    let default_fields = spec(harness).command_skill_default_fields(resource.invocation_policy);
    if !default_fields.is_empty()
        && let Some((header, body)) = split_skill_frontmatter(&document)
    {
        let mut updated = header.clone();
        for field in default_fields {
            set_frontmatter_field(&mut updated, field.name, field.value);
        }
        if updated != header {
            document = format!("---\n{}\n---\n\n{}\n", updated.join("\n"), body.trim());
        }
    }
    policy_document(resource, harness, document)
}

fn delivered_command_document(resource: &Resource, harness: HarnessId, as_skill: bool) -> String {
    if as_skill {
        command_as_skill_document(resource, harness)
    } else {
        policy_document(resource, harness, spec(harness).command_document(resource))
    }
}

/// Whether `copy` holds what delivery writes for `command` into `harness`'s Commands at `scope`.
///
/// That is the skill folder for a Harness that takes Commands as skills there, else the one
/// command file, named as delivery names it.
///
/// `command` carries its entrypoint. The fields Kitling writes for each Harness's invocation
/// policy are not compared (`crate::invocation_keys`): another Library may have delivered it
/// with another policy. `false` when `harness` takes no Commands.
#[must_use]
pub fn holds_delivered_command(
    command: &Resource,
    harness: HarnessId,
    scope: domain::resource::Scope,
    copy: &[(&str, &[u8])],
) -> bool {
    under_either_name(command, |command| {
        holds_command_named(command, harness, scope, copy)
    })
}

/// `holds` for `resource` under its slug, or for a plugin item under `<plugin>-<slug>`: a copy
/// Kitling wrote carries one of them.
fn under_either_name(resource: &Resource, holds: impl Fn(&Resource) -> bool) -> bool {
    holds(resource)
        || crate::delivered_name::as_plugin_item(resource)
            .is_ok_and(|named| matches!(named, std::borrow::Cow::Owned(_)) && holds(&named))
}

fn holds_command_named(
    command: &Resource,
    harness: HarnessId,
    scope: domain::resource::Scope,
    copy: &[(&str, &[u8])],
) -> bool {
    let adapter = spec(harness);
    if command.kind != ResourceKind::Command || !adapter.supports_kind(command.kind) {
        return false;
    }
    let (path, as_skill) = adapter.command_path(scope, &command.slug);
    let entrypoint = if as_skill {
        "SKILL.md"
    } else {
        match Path::new(&path).file_name().and_then(|name| name.to_str()) {
            Some(name) => name,
            None => return false,
        }
    };
    let delivered = delivered_command_document(command, harness, as_skill);
    crate::invocation_keys::same_apart_from_invocation_keys(
        entrypoint,
        &[(entrypoint, delivered.as_bytes())],
        copy,
    )
}

/// Whether the Skill folder `copy`, found outside every plugin folder, is a rendering of
/// `command` as an explicitly invoked skill that Kitling wrote.
///
/// It holds the files of some harness's
/// command-as-skill delivery (apart from invocation fields), carrying both markers Kitling writes
/// for a Command, `disable-model-invocation: true` in `SKILL.md` and Codex's `agents/openai.yaml`
/// `policy.allow_implicit_invocation: false`. A person's skill without those markers never
/// qualifies, whatever its body.
#[must_use]
pub fn holds_rendered_command_skill(command: &Resource, copy: &[(&str, &[u8])]) -> bool {
    if command.kind != ResourceKind::Command || !carries_command_markers(copy) {
        return false;
    }
    crate::spec::registry::HarnessRegistry::current()
        .specs()
        .filter_map(|spec| HarnessId::parse(&spec.id).ok())
        .any(|harness| {
            [
                domain::resource::Scope::User,
                domain::resource::Scope::Project,
            ]
            .into_iter()
            .any(|scope| {
                spec(harness).supports_kind(ResourceKind::Command)
                    && spec(harness).command_path(scope, &command.slug).1
                    && holds_delivered_command(command, harness, scope, copy)
            })
        })
}

fn carries_command_markers(copy: &[(&str, &[u8])]) -> bool {
    let file = |path: &str| {
        copy.iter()
            .find(|(name, _)| *name == path)
            .and_then(|(_, content)| std::str::from_utf8(content).ok())
    };
    let explicit_only = file("SKILL.md")
        .and_then(split_skill_frontmatter)
        .is_some_and(|(header, _)| {
            header
                .iter()
                .any(|line| line.trim() == "disable-model-invocation: true")
        });
    let no_implicit = file("agents/openai.yaml").is_some_and(|policy| {
        crate::spec::codec::codec(crate::spec::codec::YAML_SECTIONS).is_some_and(|codec| {
            codec.metadata_values(policy, "policy.allow_implicit_invocation") == ["false"]
        })
    });
    explicit_only && no_implicit
}

/// Whether `copy` holds what delivery writes for `agent` into `harness`'s Agents at `scope`.
///
/// `agent` carries its entrypoint. `false` when `harness` takes no Agents.
#[must_use]
pub fn holds_delivered_agent(
    agent: &Resource,
    harness: HarnessId,
    scope: domain::resource::Scope,
    copy: &[(&str, &[u8])],
) -> bool {
    under_either_name(agent, |agent| {
        holds_agent_named(agent, harness, scope, copy)
    })
}

fn holds_agent_named(
    agent: &Resource,
    harness: HarnessId,
    scope: domain::resource::Scope,
    copy: &[(&str, &[u8])],
) -> bool {
    let adapter = spec(harness);
    if agent.kind != ResourceKind::Agent || !adapter.supports_kind(agent.kind) {
        return false;
    }
    let path = adapter.agent_path(scope, &agent.slug);
    let Some(entrypoint) = Path::new(&path).file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(document) = adapter.agent_document(agent) else {
        return false;
    };
    copy.len() == 1 && copy[0].0 == entrypoint && copy[0].1 == document.content.as_bytes()
}

fn render_instruction(resource: &Resource, target: &HarnessTarget) -> Result<TargetArtifact> {
    let adapter = spec(target.harness);
    let artifact_relative_path =
        adapter.instruction_path(target.scope, &resource.slug, resource.instruction.as_ref());
    let filename = basename(&artifact_relative_path)?;
    Ok(TargetArtifact {
        root_path: target
            .install_root(resource.kind)
            .to_string_lossy()
            .into_owned(),
        artifact_relative_path,
        primary_relative_path: filename.clone(),
        directory: false,
        compatibility: Compatibility::Exact,
        note: "Rendered as a standalone instruction file; existing files are never merged."
            .to_owned(),
        files: vec![TargetArtifactFile {
            relative_path: filename.clone(),
            target_relative_path: filename,
            content: resource.entrypoint_content.as_bytes().to_vec(),
            executable: false,
            media_type: "text/markdown".to_owned(),
        }],
    })
}

fn replace_entrypoint(
    resource: &Resource,
    bundle: &CanonicalBundle,
    content: &str,
) -> Vec<TargetArtifactFile> {
    bundle
        .files()
        .iter()
        .map(|file| {
            if file.relative_path == resource.entrypoint_path {
                TargetArtifactFile {
                    relative_path: file.relative_path.clone(),
                    target_relative_path: file.relative_path.clone(),
                    content: content.as_bytes().to_vec(),
                    executable: file.executable,
                    media_type: "text/markdown".to_owned(),
                }
            } else {
                TargetArtifactFile {
                    relative_path: file.relative_path.clone(),
                    target_relative_path: file.relative_path.clone(),
                    content: file.content.clone(),
                    executable: file.executable,
                    media_type: file.media_type.clone(),
                }
            }
        })
        .collect()
}

fn basename(path: &str) -> Result<String> {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .map(ToOwned::to_owned)
        .ok_or_else(|| HarnessError::UnsafeRelativePath(path.to_owned()))
}

pub(crate) fn render_shared_skill(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    harnesses: &[HarnessId],
    shared_path: &str,
) -> Result<TargetArtifact> {
    let resource = crate::delivered_name::as_delivered(resource, target)?;
    render_shared_source_skill(&resource, bundle, target, harnesses, shared_path)
}

/// [`render_shared_skill`] into a folder the Skill was adopted from: the folder keeps its own
/// name, so the `name` in its frontmatter is never changed to the delivered name.
pub(crate) fn render_shared_source_skill(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    harnesses: &[HarnessId],
    shared_path: &str,
) -> Result<TargetArtifact> {
    render_skill_for_harnesses(resource, bundle, target, harnesses).map_err(|error| match error {
        HarnessError::IncompatibleSharedSource {
            harness,
            conflicting_harness,
            relative_path,
            ..
        } => HarnessError::IncompatibleSharedSource {
            path: shared_path.to_owned(),
            harness,
            conflicting_harness,
            relative_path,
        },
        other => other,
    })
}

fn render_skill(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
) -> Result<TargetArtifact> {
    render_skill_for_harnesses(resource, bundle, target, &[target.harness])
}

fn invocation_fields(
    resource: &Resource,
    harnesses: &[HarnessId],
    sharing: usize,
    artifact_relative_path: &str,
) -> Result<BTreeMap<&'static str, (HarnessId, Option<&'static str>)>> {
    let mut fields = BTreeMap::new();
    for (index, &harness) in harnesses.iter().enumerate() {
        for field in spec(harness).invocation_policy_fields(resource.invocation_policy) {
            if index >= sharing && field.value.is_none() {
                continue;
            }
            if let Some(&(owner, value)) = fields.get(field.name)
                && value != field.value
            {
                return Err(HarnessError::IncompatibleSharedSource {
                    path: artifact_relative_path.to_owned(),
                    harness: owner,
                    conflicting_harness: harness,
                    relative_path: resource.entrypoint_path.clone(),
                });
            }
            fields.insert(field.name, (harness, field.value));
        }
    }
    Ok(fields)
}

fn render_skill_for_harnesses(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    harnesses: &[HarnessId],
) -> Result<TargetArtifact> {
    let artifact_relative_path = spec(target.harness).skill_path(target.scope, &resource.slug);
    // Harnesses that read the Target's folder without writing it (spec `user_readers` /
    // `project_readers`) add the fields the policy sets for them, so each reads the same policy
    // from the same bytes. They remove nothing: a Skill that sets nothing for them renders
    // exactly as for the writer.
    let sharing = harnesses.len();
    let mut harnesses = harnesses.to_vec();
    for reader in spec(target.harness).skill_folder_readers(target.scope) {
        if !harnesses.contains(&reader) {
            harnesses.push(reader);
        }
    }
    let harnesses = harnesses.as_slice();
    let fields = invocation_fields(resource, harnesses, sharing, &artifact_relative_path)?;
    let mut document = skill_document(resource);
    if !fields.is_empty() {
        let (header, body) =
            split_skill_frontmatter(&document).unwrap_or_else(|| (Vec::new(), document.clone()));
        let mut updated = header.clone();
        for (name, (_, value)) in fields {
            set_frontmatter_field(&mut updated, name, value);
        }
        if updated != header {
            document = format!("---\n{}\n---\n\n{}\n", updated.join("\n"), body.trim());
        }
    }
    let mut files = replace_entrypoint(resource, bundle, &document);
    // A skill's eval cases travel with it but are never delivered.
    files.retain(|file| !domain::eval_suite::is_eval_path(&file.relative_path));
    let mut supplemental_files = BTreeMap::new();
    for &harness in harnesses {
        let adapter = spec(harness);
        for supplemental in adapter.supplemental_skill_files(resource) {
            let canonical = files
                .iter()
                .find(|file| file.relative_path == supplemental.relative_path);
            let content = if let Some(file) = canonical {
                adapter
                    .merge_supplemental_skill_file(
                        resource,
                        supplemental.relative_path,
                        &file.content,
                        supplemental.content,
                    )
                    .ok_or_else(|| {
                        HarnessError::RunSettingsUnwritable(supplemental.relative_path.to_owned())
                    })?
            } else if supplemental.create_if_missing {
                supplemental.content
            } else {
                continue;
            };
            let file = TargetArtifactFile {
                relative_path: supplemental.relative_path.to_owned(),
                target_relative_path: supplemental.relative_path.to_owned(),
                content,
                executable: canonical.is_some_and(|file| file.executable),
                media_type: supplemental.media_type.to_owned(),
            };
            if let Some((owner, previous)) = supplemental_files.get(supplemental.relative_path)
                && previous != &file
            {
                return Err(HarnessError::IncompatibleSharedSource {
                    path: artifact_relative_path,
                    harness: *owner,
                    conflicting_harness: harness,
                    relative_path: file.relative_path,
                });
            }
            supplemental_files.insert(supplemental.relative_path, (harness, file));
        }
    }
    for (_, (_, supplemental)) in supplemental_files {
        if let Some(file) = files
            .iter_mut()
            .find(|file| file.relative_path == supplemental.relative_path)
        {
            *file = supplemental;
        } else {
            files.push(supplemental);
        }
    }
    let primary_relative_path = files
        .iter()
        .find(|file| file.relative_path == resource.entrypoint_path)
        .map(|file| file.target_relative_path.clone())
        .ok_or(HarnessError::RenderedResourceChanged)?;
    Ok(TargetArtifact {
        root_path: target
            .install_root(resource.kind)
            .to_string_lossy()
            .into_owned(),
        artifact_relative_path,
        primary_relative_path,
        directory: true,
        compatibility: if resource.invocation_policy.user == InvocationSetting::Inherit {
            Compatibility::Exact
        } else {
            Compatibility::Lossy
        },
        note: "Uses the shared Agent Skills bundle format.".to_owned(),
        files,
    })
}

fn render_agent(resource: &Resource, target: &HarnessTarget) -> Result<TargetArtifact> {
    let harness = target.harness;
    let adapter = spec(harness);
    let artifact_relative_path = adapter.agent_path(target.scope, &resource.slug);
    let exact_native_format = adapter.is_native_agent_format(resource.format);
    let document =
        adapter
            .agent_document(resource)
            .ok_or_else(|| HarnessError::UnsupportedResourceKind {
                harness: crate::spec::display_name(harness).to_owned(),
                kind: format!("{:?}", resource.kind),
            })?;
    Ok(TargetArtifact {
        root_path: target
            .install_root(resource.kind)
            .to_string_lossy()
            .into_owned(),
        artifact_relative_path: artifact_relative_path.clone(),
        primary_relative_path: basename(&artifact_relative_path)?,
        directory: false,
        compatibility: adapter.agent_compatibility(exact_native_format),
        note: adapter.agent_note(exact_native_format).to_owned(),
        files: vec![TargetArtifactFile {
            relative_path: basename(&artifact_relative_path)?,
            target_relative_path: basename(&artifact_relative_path)?,
            content: document.content.into_bytes(),
            executable: false,
            media_type: document.media_type,
        }],
    })
}

/// The install-root-relative path of the native command file this Command was discovered from
/// in the target's own Harness and scope.
///
/// That file is the Command's copy in the Harness: delivery keeps it where it is, in its native
/// format, rather than writing a second representation (Claude Code would otherwise get a
/// `skills/<slug>` beside its `commands/<slug>.md`, and the command twice).
fn native_command_source_path(resource: &Resource, target: &HarnessTarget) -> Option<String> {
    let native_format = spec(target.harness).native_command_format()?;
    let root = target.install_root(resource.kind);
    let canonical_root = root.canonicalize().ok();
    resource
        .sources
        .iter()
        .filter(|source| {
            source.format == native_format
                && crate::spec::policy::source_matches_primary_target(source, target, resource.kind)
        })
        .find_map(|source| {
            let logical = Path::new(&source.logical_path);
            let relative = logical.strip_prefix(&root).ok().or_else(|| {
                canonical_root
                    .as_deref()
                    .and_then(|root| Path::new(&source.real_path).strip_prefix(root).ok())
            })?;
            crate::filesystem::confinement::safe_relative(relative.to_str()?)
                .ok()
                .and_then(|relative| relative.to_str().map(ToOwned::to_owned))
        })
}

fn native_command_document(resource: &Resource, harness: HarnessId) -> String {
    let adapter = spec(harness);
    let document = adapter.command_document(resource);
    let expressed = crate::discovery::candidate_metadata::metadata_for(
        resource.kind,
        resource.format,
        harness,
        &[],
        document.as_bytes(),
    )
    .invocation_policy;
    if expressed == resource.invocation_policy {
        return document;
    }
    let current = adapter.invocation_policy_fields(expressed);
    let fields: Vec<_> = adapter
        .invocation_policy_fields(resource.invocation_policy)
        .into_iter()
        .filter(|field| !current.contains(field))
        .collect();
    // The header is read where discovery reads it: after a BOM, whitespace and leading HTML
    // comments, which are kept as they are.
    let header_start =
        document.len() - domain::skill_frontmatter::after_leading_comments(&document).len();
    let (prefix, rest) = document.split_at(header_start);
    // `rest` opens with the `---` line; the closing one follows the header's lines.
    let Some((open, close)) = crate::discovery::candidate_metadata::split_frontmatter(rest)
        .filter(|frontmatter| frontmatter.body.is_some())
        .map(|frontmatter| (0, 1 + frontmatter.header.split_inclusive('\n').count()))
    else {
        let added: Vec<String> = fields
            .iter()
            .filter_map(|field| Some(format!("{}: {}", field.name, field.value?)))
            .collect();
        if added.is_empty() {
            return document;
        }
        return format!("---\n{}\n---\n\n{document}", added.join("\n"));
    };
    let mut lines: Vec<String> = rest.split_inclusive('\n').map(ToOwned::to_owned).collect();
    let newline = if lines[open].ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut close = close;
    for field in fields {
        let prefix = format!("{}:", field.name);
        let existing =
            (open + 1..close).find(|&index| lines[index].trim_start().starts_with(&prefix));
        match (existing, field.value) {
            (Some(index), Some(value)) => {
                let line = lines[index].trim_end_matches(['\r', '\n']);
                if line.trim_start()[prefix.len()..].trim() != value {
                    let ending = &lines[index][line.len()..];
                    lines[index] = format!("{}: {value}{ending}", field.name);
                }
            }
            (Some(index), None) => {
                lines.remove(index);
                close -= 1;
            }
            (None, Some(value)) => {
                lines.insert(close, format!("{}: {value}{newline}", field.name));
                close += 1;
            }
            (None, None) => {}
        }
    }
    format!("{prefix}{}", lines.concat())
}

fn render_native_command(
    resource: &Resource,
    target: &HarnessTarget,
    artifact_relative_path: String,
) -> Result<TargetArtifact> {
    let filename = basename(&artifact_relative_path)?;
    Ok(TargetArtifact {
        root_path: target
            .install_root(resource.kind)
            .to_string_lossy()
            .into_owned(),
        artifact_relative_path,
        primary_relative_path: filename.clone(),
        directory: false,
        compatibility: Compatibility::Exact,
        note: "Kept as the native command it was discovered from.".to_owned(),
        files: vec![TargetArtifactFile {
            relative_path: filename.clone(),
            target_relative_path: filename,
            content: native_command_document(resource, target.harness).into_bytes(),
            executable: false,
            media_type: "text/markdown".to_owned(),
        }],
    })
}

#[must_use]
pub fn generated_supplemental_skill_files(resource: &Resource) -> Vec<(String, Vec<u8>)> {
    crate::spec::registry::HarnessRegistry::current()
        .specs()
        .flat_map(|spec| spec.supplemental_skill_files(resource))
        .map(|file| (file.relative_path.to_owned(), file.content))
        .collect()
}

/// Where delivery writes `resource` at `target`: the folder or file under its delivered name, or
/// the native command file it was found in.
///
/// `None` for an Instruction, whose place is its own setting, and for a kind the Target does not
/// take.
#[must_use]
pub fn delivery_path(resource: &Resource, target: &HarnessTarget) -> Option<std::path::PathBuf> {
    let adapter = spec(target.harness);
    if !target.supports_kind(resource.kind) || !adapter.supports_kind(resource.kind) {
        return None;
    }
    let name = crate::delivered_name::delivered_name(resource, target);
    let relative = match resource.kind {
        ResourceKind::Skill => adapter.skill_path(target.scope, &name),
        ResourceKind::Agent => adapter.agent_path(target.scope, &name),
        ResourceKind::Command => native_command_source_path(resource, target)
            .unwrap_or_else(|| adapter.command_path(target.scope, &name).0),
        ResourceKind::Instruction => return None,
    };
    Some(target.install_root(resource.kind).join(relative))
}

/// The harness that takes the person's Commands as Skills in the folder holding `path` (Claude
/// Code's `~/.claude/skills`), or whose former Kitling plugin folder holds it.
#[must_use]
pub fn commands_as_skills_harness(
    environment: &crate::inventory::HarnessEnvironment,
    path: &Path,
) -> Option<HarnessId> {
    crate::spec::registry::HarnessRegistry::current()
        .specs()
        .filter(|adapter| adapter.supports_kind(ResourceKind::Command))
        .find_map(|adapter| {
            let root = adapter.configuration_root(environment)?;
            let (relative, as_skill) = adapter.command_path(domain::resource::Scope::User, "_");
            let folder = root.join(Path::new(&relative).parent()?);
            (as_skill
                && path.starts_with(&folder)
                && (path.parent() == Some(folder.as_path())
                    || crate::kitling_plugin::is_in_kitling_folder(environment, path)))
            .then(|| HarnessId::parse(&adapter.id).ok())
            .flatten()
        })
}

/// Replaces the rendering with the Library's own files when `current`, already at `artifact`,
/// holds exactly those: an item found in place is delivered as it is, never rewritten to add
/// what a fresh copy would carry (a title, a harness's extra file) or to drop its eval cases.
/// A run choice made in Kitling that the files do not say themselves is still written.
pub(crate) fn keep_as_found(
    rendered: &mut TargetArtifact,
    resource: &Resource,
    target: &HarnessTarget,
    bundle: &CanonicalBundle,
    artifact: &Path,
    current: &[crate::fingerprint::TargetArtifactEntry],
) {
    let files = bundle.files();
    if current.is_empty()
        || current.len() != files.len()
        || (!rendered.directory && files.len() != 1)
    {
        return;
    }
    let holds_the_library_files = files.iter().all(|file| {
        let path = if rendered.directory {
            artifact.join(&file.relative_path)
        } else {
            artifact.to_path_buf()
        };
        current.iter().any(|entry| {
            Path::new(&entry.path) == path
                && entry.executable == file.executable
                && entry.digest == crate::fingerprint::sha256(&file.content)
        })
    });
    if !holds_the_library_files || !files_say_the_policy(resource, target.harness, bundle) {
        return;
    }
    rendered.files = files
        .iter()
        .map(|file| {
            let target_relative_path = if rendered.directory {
                file.relative_path.clone()
            } else {
                rendered.primary_relative_path.clone()
            };
            TargetArtifactFile {
                relative_path: target_relative_path.clone(),
                target_relative_path,
                content: file.content.clone(),
                executable: file.executable,
                media_type: file.media_type.clone(),
            }
        })
        .collect();
}

/// Whether the Library's files, read as discovery reads them, already say who may run
/// `resource`.
fn files_say_the_policy(resource: &Resource, harness: HarnessId, bundle: &CanonicalBundle) -> bool {
    crate::discovery::candidate_metadata::stated_invocation_policy(
        resource.kind,
        resource.format,
        harness,
        &resource.entrypoint_path,
        bundle
            .files()
            .iter()
            .map(|file| (file.relative_path.as_str(), file.content.as_slice())),
    ) == Some(resource.invocation_policy)
}

pub fn render(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
) -> Result<TargetArtifact> {
    let name = crate::delivered_name::delivered_name(resource, target);
    render_named(resource, bundle, target, name)
}

/// [`render`] under `name` instead of the delivered name: what a copy an earlier Kitling wrote
/// under another name holds.
pub fn render_named(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    name: String,
) -> Result<TargetArtifact> {
    let harness = target.harness;
    let adapter = spec(harness);
    if !adapter.supports_kind(resource.kind) {
        return Err(HarnessError::UnsupportedResourceKind {
            harness: crate::spec::display_name(harness).to_owned(),
            kind: format!("{:?}", resource.kind),
        });
    }
    let delivered = crate::delivered_name::renamed(resource, name)?;
    let resource = &*delivered;
    if resource.kind == ResourceKind::Skill {
        return render_skill(resource, bundle, target);
    }

    if resource.kind == ResourceKind::Agent {
        return render_agent(resource, target);
    }

    if resource.kind == ResourceKind::Instruction {
        return render_instruction(resource, target);
    }

    let (artifact_relative_path, mapped_to_skill) =
        adapter.command_path(target.scope, &resource.slug);
    if let Some(source_path) = native_command_source_path(resource, target)
        && source_path != artifact_relative_path
    {
        return render_native_command(resource, target, source_path);
    }
    let content = delivered_command_document(resource, harness, mapped_to_skill);
    let filename = if mapped_to_skill {
        "SKILL.md".to_owned()
    } else {
        basename(&artifact_relative_path)?
    };
    Ok(TargetArtifact {
        root_path: target
            .install_root(resource.kind)
            .to_string_lossy()
            .into_owned(),
        artifact_relative_path,
        primary_relative_path: filename.clone(),
        directory: mapped_to_skill,
        compatibility: adapter.command_compatibility(),
        note: adapter.command_note(target.scope).to_owned(),
        files: vec![TargetArtifactFile {
            relative_path: filename.clone(),
            target_relative_path: filename,
            content: content.into_bytes(),
            executable: false,
            media_type: "text/markdown".to_owned(),
        }],
    })
}

#[cfg(test)]
mod tests;
