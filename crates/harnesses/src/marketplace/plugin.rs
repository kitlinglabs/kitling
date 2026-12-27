//! Plugin layouts: the skills, agents, and commands a plugin's files hold (its members), the
//! parts Kitling does not import, and the members that only partly work on their own.

use super::{CatalogError, MAX_NAME_CHARS, bounded, parse_json, relative_path};
use domain::resource::ResourceKind;
use domain::upstream::{UpstreamFile, UpstreamPath, UpstreamSnapshot};
use engine::marketplace::NotImported;
use serde_json::Value;
use std::collections::BTreeSet;

pub const HARNESS_PLUGIN_MANIFESTS: [&str; 3] = [
    ".claude-plugin/plugin.json",
    ".codex-plugin/plugin.json",
    ".cursor-plugin/plugin.json",
];

pub(crate) const PLUGIN_MANIFESTS: [&str; 6] = [
    HARNESS_PLUGIN_MANIFESTS[0],
    HARNESS_PLUGIN_MANIFESTS[1],
    HARNESS_PLUGIN_MANIFESTS[2],
    ".antigravity-plugin/plugin.json",
    ".gemini-plugin/plugin.json",
    "plugin.json",
];

/// Folders of a plugin that hold its components, never part of a plugin that is one root skill.
const COMPONENT_FOLDERS: [&str; 11] = [
    ".claude-plugin",
    ".codex-plugin",
    ".cursor-plugin",
    ".antigravity-plugin",
    ".gemini-plugin",
    ".agents/plugins",
    "hooks",
    "commands",
    "monitors",
    "output-styles",
    "bin",
];

/// Files of a plugin that are its components, never part of a plugin that is one root skill.
const COMPONENT_FILES: [&str; 6] = [
    "plugin.json",
    ".mcp.json",
    "mcp.json",
    ".lsp.json",
    "settings.json",
    ".app.json",
];

const DECLARED_PARTS: [(&str, NotImported); 7] = [
    ("hooks", NotImported::Hooks),
    ("mcpServers", NotImported::McpServers),
    ("lspServers", NotImported::LspServers),
    ("settings", NotImported::Settings),
    ("monitors", NotImported::Monitors),
    ("outputStyles", NotImported::OutputStyles),
    ("apps", NotImported::Apps),
];

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PluginContents {
    pub members: Vec<(Option<UpstreamPath>, ResourceKind)>,
    pub not_imported: Vec<NotImported>,
}

pub(super) fn declared_parts(value: &Value) -> Vec<NotImported> {
    DECLARED_PARTS
        .iter()
        .filter(|(field, _)| value.get(field).is_some())
        .map(|(_, part)| *part)
        .collect()
}

fn manifest_paths(value: Option<&Value>) -> Result<Vec<Option<UpstreamPath>>, CatalogError> {
    let paths: Vec<&str> = match value {
        Some(Value::String(path)) => vec![path.as_str()],
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    paths
        .into_iter()
        .map(|path| {
            if path != "." && !path.starts_with("./") {
                return Err(CatalogError::Invalid(format!(
                    "a component path must start with ./: {}",
                    bounded(path, MAX_NAME_CHARS)
                )));
            }
            relative_path(path).map_err(CatalogError::Invalid)
        })
        .collect()
}

fn under(path: &str, folder: &UpstreamPath) -> Option<String> {
    path.strip_prefix(folder.as_str())
        .and_then(|rest| rest.strip_prefix('/'))
        .map(str::to_owned)
}

fn is_under(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/'))
}

const fn is_entrypoint(name: &str) -> bool {
    name.eq_ignore_ascii_case("SKILL.md")
}

fn is_markdown(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

struct Manifest {
    definition: Value,
    manifest: Value,
}

impl Manifest {
    fn read(files: &[UpstreamFile], definition: Option<&str>) -> Result<Self, CatalogError> {
        let manifest = PLUGIN_MANIFESTS
            .iter()
            .find_map(|path| files.iter().find(|file| file.path == *path))
            .map(|file| parse_json(&file.content))
            .transpose()?
            .unwrap_or(Value::Null);
        let definition = definition
            .map(|definition| parse_json(definition.as_bytes()))
            .transpose()?
            .unwrap_or(Value::Null);
        Ok(Self {
            definition,
            manifest,
        })
    }

    fn field(&self, name: &str) -> Option<&Value> {
        self.definition
            .get(name)
            .or_else(|| self.manifest.get(name))
            .or_else(|| {
                self.manifest
                    .pointer("/extensions/com.openai")
                    .and_then(|extension| extension.get(name))
            })
    }
}

fn skill_folders(files: &[UpstreamFile], roots: &[UpstreamPath]) -> Vec<UpstreamPath> {
    let mut found = Vec::new();
    for root in roots {
        let mut folders = BTreeSet::new();
        for file in files {
            let Some(rest) = under(&file.path, root) else {
                continue;
            };
            match rest.split('/').collect::<Vec<_>>().as_slice() {
                [name] if is_entrypoint(name) => {
                    folders.insert(root.to_string());
                }
                [folder, name] if is_entrypoint(name) => {
                    folders.insert(format!("{root}/{folder}"));
                }
                _ => {}
            }
        }
        found.extend(
            folders
                .iter()
                .filter(|folder| {
                    !folders
                        .iter()
                        .any(|other| other != *folder && is_under(folder, other))
                })
                .filter_map(|folder| UpstreamPath::parse(folder).ok()),
        );
    }
    found
}

fn agent_files(
    files: &[UpstreamFile],
    manifest: &Manifest,
) -> Result<Vec<UpstreamPath>, CatalogError> {
    Ok(match manifest.field("agents") {
        Some(value) => manifest_paths(Some(value))?
            .into_iter()
            .flatten()
            .filter(|path| {
                is_markdown(path.as_str()) && files.iter().any(|file| file.path == path.as_str())
            })
            .collect(),
        None => files
            .iter()
            .filter(|file| file.path.starts_with("agents/") && is_markdown(&file.path))
            .filter_map(|file| UpstreamPath::parse(&file.path).ok())
            .collect(),
    })
}

fn command_files(
    files: &[UpstreamFile],
    manifest: &Manifest,
) -> Result<(Vec<UpstreamPath>, bool), CatalogError> {
    let mut inline = false;
    let paths = match manifest.field("commands") {
        Some(Value::Object(map)) => {
            let mut paths = Vec::new();
            for entry in map.values() {
                match entry.get("source").and_then(Value::as_str) {
                    Some(source) => paths.extend(manifest_paths(Some(&Value::from(source)))?),
                    None => inline = true,
                }
            }
            paths
        }
        Some(value) => manifest_paths(Some(value))?,
        None => vec![UpstreamPath::parse("commands").ok()],
    };
    let mut found = Vec::new();
    for path in paths.into_iter().flatten() {
        if files.iter().any(|file| file.path == path.as_str()) && is_markdown(path.as_str()) {
            found.push(path);
            continue;
        }
        found.extend(
            files
                .iter()
                .filter(|file| {
                    under(&file.path, &path).is_some_and(|rest| !rest.contains('/'))
                        && is_markdown(&file.path)
                })
                .filter_map(|file| UpstreamPath::parse(&file.path).ok()),
        );
    }
    Ok((found, inline))
}

fn not_imported(files: &[UpstreamFile], manifest: &Manifest, inline: bool) -> Vec<NotImported> {
    let has = |path: &str| files.iter().any(|file| file.path == path);
    let has_under = |folder: &str| files.iter().any(|file| is_under(&file.path, folder));
    let mut parts = DECLARED_PARTS
        .iter()
        .filter(|(field, _)| manifest.field(field).is_some())
        .map(|(_, part)| *part)
        .collect::<BTreeSet<_>>();
    for (present, part) in [
        (has("hooks/hooks.json"), NotImported::Hooks),
        (has(".mcp.json") || has("mcp.json"), NotImported::McpServers),
        (has(".lsp.json"), NotImported::LspServers),
        (has("settings.json"), NotImported::Settings),
        (
            has("monitors/monitors.json")
                || manifest
                    .manifest
                    .pointer("/experimental/monitors")
                    .is_some(),
            NotImported::Monitors,
        ),
        (has_under("output-styles"), NotImported::OutputStyles),
        (has_under("bin"), NotImported::Executables),
        (has(".app.json"), NotImported::Apps),
        (inline, NotImported::InlineCommands),
    ] {
        if present {
            parts.insert(part);
        }
    }
    parts.into_iter().collect()
}

/// Reads what the plugin `files` (relative to the plugin folder) hold.
///
/// That is its skills, agents, and commands, and the parts that are Not imported. `definition`
/// is the member fields of a catalog entry that defines its plugin (`strict: false`), which win
/// over the manifest's.
pub fn plugin_contents(
    files: &[UpstreamFile],
    definition: Option<&str>,
) -> Result<PluginContents, CatalogError> {
    let manifest = Manifest::read(files, definition)?;
    let (commands, inline) = command_files(files, &manifest)?;
    // A lone `SKILL.md` at the root is a plugin of one skill.
    let root_skill = manifest.field("skills").is_none()
        && !files.iter().any(|file| is_under(&file.path, "skills"))
        && files.iter().any(|file| is_entrypoint(&file.path));
    let mut members = Vec::new();
    if root_skill {
        members.push((None, ResourceKind::Skill));
    } else {
        // When a `strict: false` catalog entry explicitly lists `skills`, scan only those paths
        // so multi-plugin repositories sharing `"source": "./"` do not sweep sibling plugins.
        // Otherwise `skills/` is scanned alongside any paths declared in `plugin.json`.
        let roots = if let Some(defined_skills) = manifest.definition.get("skills") {
            manifest_paths(Some(defined_skills))?
        } else {
            let mut roots = vec![UpstreamPath::parse("skills").ok()];
            roots.extend(manifest_paths(manifest.field("skills"))?);
            roots
        };
        let roots = roots.into_iter().flatten().collect::<Vec<_>>();
        let mut taken = BTreeSet::new();
        for (path, kind) in skill_folders(files, &roots)
            .into_iter()
            .map(|path| (path, ResourceKind::Skill))
            .chain(
                agent_files(files, &manifest)?
                    .into_iter()
                    .map(|path| (path, ResourceKind::Agent)),
            )
            .chain(
                commands
                    .into_iter()
                    .map(|path| (path, ResourceKind::Command)),
            )
        {
            if taken.insert(path.clone()) {
                members.push((Some(path), kind));
            }
        }
        members.sort_by(|left, right| left.0.cmp(&right.0));
    }
    Ok(PluginContents {
        members,
        not_imported: not_imported(files, &manifest, inline),
    })
}

/// Whether the plugin file at `path` is one of its components (its manifests, hooks, servers,
/// settings, programs, agents, or commands), which a plugin of one root skill never delivers
/// as part of that skill.
pub(crate) fn is_component(path: &str) -> bool {
    COMPONENT_FILES.contains(&path)
        || COMPONENT_FOLDERS
            .iter()
            .any(|folder| is_under(path, folder))
        || (is_under(path, "agents") && is_markdown(path))
}

/// The files of the plugin member at `path` in `snapshot`, relative to the member.
///
/// A skill folder's files, or an agent or command file by its name. A plugin of one root skill
/// (`None`) is every file but the plugin's components, so a manifest change alone never changes
/// the skill.
#[must_use]
pub fn member_files(snapshot: &UpstreamSnapshot, path: Option<&UpstreamPath>) -> Vec<UpstreamFile> {
    plugin_member_files(&snapshot.files, path)
}

#[must_use]
pub fn plugin_member_files(
    files: &[UpstreamFile],
    path: Option<&UpstreamPath>,
) -> Vec<UpstreamFile> {
    let mut files = domain::upstream::member_files_in(files, path);
    if path.is_none() {
        files.retain(|file| !is_component(&file.path));
    }
    files
}
